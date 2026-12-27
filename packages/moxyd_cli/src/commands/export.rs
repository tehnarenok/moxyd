use std::{
    io::{self, ErrorKind, Write, stderr},
    path::{Path, PathBuf},
};

use futures::{StreamExt, TryStreamExt, future::ready, stream::BoxStream};
use moxyd_auth::{MediaType, ObjectId, Uuid};
use moxyd_core::{Core, Original};
use tokio::{fs, io::AsyncWriteExt};

use crate::{
    args::{Area, ConfigArgs, Within},
    config,
    error::{Error, Result, chain},
};

/// Objects at once.
const EXPORT_JOBS: usize = 8;
/// Only for the user who runs the command: the bucket may be encrypted because
/// nobody else may see the content.
const FILE_MODE: u32 = 0o600;
const FOLDER_MODE: u32 = 0o700;

#[derive(Default)]
struct Counts {
    exported: u64,
    skipped: u64,
    failed: u64,
    /// Folders of the storage, with an unknown number of objects.
    not_listed: u64,
}

enum Outcome {
    Exported,
    /// It was there from an earlier run.
    Skipped,
}

enum Problem {
    /// Only this object. The others can still be exported.
    Object(Uuid, moxyd_core::Error),
    /// Some objects are not known. All that are can still be exported.
    List(moxyd_core::Error),
    /// Writing the file of this object, for example because the disk is full.
    File(Uuid, PathBuf, io::Error),
}

pub async fn export(
    args: &ConfigArgs,
    bucket: String,
    dir: &Path,
    within: Option<&Within>,
) -> Result<()> {
    let config = config::read(args)?;
    let area = match within {
        Some(within) => Area::within(bucket.clone(), within),
        None => Area {
            bucket: bucket.clone(),
            scope: moxyd_auth::Scope::Any,
        },
    };
    area.check(&config)?;
    let core = Core::new(config.core)?;
    // Otherwise a missing S3 bucket would look like one without objects.
    core.check().await?;

    say("the exported files are not encrypted, keep them in a safe place");
    let value = within.and_then(|within| within.value.clone());
    let objects = core
        .objects(&bucket, within.map(|within| &*within.tenant))?
        .try_filter(move |object| {
            let found = object.tenant.as_ref().and_then(|t| t.value.as_ref());
            ready(value.is_none() || found == value.as_ref())
        })
        .boxed();

    let mut counts = Counts::default();
    let result = export_all(&core, objects, dir, &mut counts).await;
    let Counts {
        exported,
        skipped,
        failed,
        not_listed,
    } = counts;
    say(&format!(
        "exported {exported}, skipped {skipped} that were already there, failed {failed}"
    ));
    result?;
    match (failed, not_listed) {
        (0, 0) => Ok(()),
        (_, 0) => Err(Error::Failed("some objects were not exported".into())),
        _ => Err(Error::Failed(
            "the storage could not be listed completely, so objects may be missing".into(),
        )),
    }
}

/// Fails only if there is no sense in going on.
async fn export_all(
    core: &Core,
    objects: BoxStream<'_, moxyd_core::Result<ObjectId>>,
    dir: &Path,
    counts: &mut Counts,
) -> Result<()> {
    let mut results = objects
        .map(async |object| export_one(core, object.map_err(Problem::List)?, dir).await)
        .buffer_unordered(EXPORT_JOBS);

    while let Some(result) = results.next().await {
        match result {
            Ok(Outcome::Exported) => counts.exported += 1,
            Ok(Outcome::Skipped) => counts.skipped += 1,
            Err(Problem::List(err)) => {
                counts.not_listed += 1;
                say(&format!("cannot list some objects: {}", chain(&err)));
            }
            Err(Problem::Object(id, err)) => {
                counts.failed += 1;
                say(&format!("failed: {id}: {}", chain(&err)));
            }
            Err(Problem::File(id, path, err)) if is_taken(&err) && dir.is_dir() => {
                counts.failed += 1;
                say(&format!(
                    "failed: {id}: `{}` is taken: {err}",
                    path.display()
                ));
            }
            Err(Problem::File(_, path, err)) => {
                let what = format!("cannot write `{}`", path.display());
                return Err(Error::failed(&what, &err));
            }
        }
    }
    Ok(())
}

/// A file is where a folder should be, or the other way around. That can happen if a
/// tenant is called `images` or `files`, and concerns only this object.
fn is_taken(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::NotADirectory | ErrorKind::AlreadyExists | ErrorKind::IsADirectory
    )
}

async fn export_one(core: &Core, object: ObjectId, dir: &Path) -> Result<Outcome, Problem> {
    let failed = |err| Problem::Object(object.id, err);
    let original = core.original(&object).await.map_err(failed)?;
    let folder = folder(dir, &object);
    let mut name = object.id.to_string();
    if let Some(extension) = original.extension() {
        name = format!("{name}.{extension}");
    }

    let path = folder.join(&name);
    if let Ok(existing) = fs::metadata(&path).await
        && existing.is_file()
        && existing.len() == original.size()
    {
        return Ok(Outcome::Skipped);
    }

    let on_disk = |err| Problem::File(object.id, path.clone(), err);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(FOLDER_MODE)
        .create(&folder)
        .await
        .map_err(on_disk)?;
    let unfinished = folder.join(format!("{name}.part"));
    // From an interrupted run. It would keep its own mode.
    let _ = fs::remove_file(&unfinished).await;
    let written = match write(original, &unfinished, failed, on_disk).await {
        Ok(()) => fs::rename(&unfinished, &path).await.map_err(on_disk),
        Err(err) => Err(err),
    };
    if written.is_err() {
        // The first error matters more, and the next run replaces it anyway.
        let _ = fs::remove_file(&unfinished).await;
    }
    written.map(|()| Outcome::Exported)
}

/// Succeeds only if the content is complete, correct and on the disk.
async fn write(
    original: Original,
    path: &Path,
    failed: impl Fn(moxyd_core::Error) -> Problem,
    on_disk: impl Fn(io::Error) -> Problem,
) -> Result<(), Problem> {
    let mut body = original.read().await.map_err(&failed)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
        .await
        .map_err(&on_disk)?;
    while let Some(bytes) = body.try_next().await.map_err(&failed)? {
        file.write_all(&bytes).await.map_err(&on_disk)?;
    }
    file.flush().await.map_err(&on_disk)?;
    file.sync_all().await.map_err(&on_disk)
}

/// `<dir>/<tenant>/<value>/images`, or `<dir>/images` without a tenant. The names are
/// safe: they were checked when the object was listed.
fn folder(dir: &Path, object: &ObjectId) -> PathBuf {
    let mut folder = dir.to_owned();
    if let Some(tenant) = &object.tenant {
        folder.push(&tenant.name);
        folder.extend(&tenant.value);
    }
    folder.push(match object.media {
        MediaType::Files => "files",
        MediaType::Images => "images",
    });
    folder
}

/// Not a result, so not on stdout.
fn say(text: &str) {
    let _ = writeln!(stderr(), "{text}");
}
