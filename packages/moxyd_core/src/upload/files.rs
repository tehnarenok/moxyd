use bytes::BytesMut;
use futures::{StreamExt, stream};
use moxyd_storage::{ObjectId, Part, TokenName};

use super::{Input, MediaInfo, Uploaded};
use crate::{
    Inner,
    config::{Files, Unknown},
    error::{Error, Result},
    meta::{Media, Meta},
    read::key,
    types::{self, FileType, HEAD_LEN},
};

impl Inner {
    /// Never in memory as a whole.
    pub(super) async fn upload_file(
        &self,
        object: ObjectId,
        files: &Files,
        token: Option<&TokenName>,
        mut input: Input,
    ) -> Result<Uploaded> {
        // Before the body is read. Nobody waits: a slow client could hold up all
        // the others.
        let permit = self.file_uploads.try_acquire();
        let _permit = permit.map_err(|_| Error::busy("limits.file_uploads"))?;

        let mut head = BytesMut::new();
        while head.len() < HEAD_LEN
            && let Some(bytes) = input.next().await?
        {
            head.extend_from_slice(&bytes);
        }
        let file = types::detect(&head[..head.len().min(HEAD_LEN)]);
        if !is_allowed(files, file) {
            return Err(Error::TypeNotAllowed);
        }
        let content_type = file.map_or(types::UNKNOWN, |file| file.mime);

        let body = stream::iter([Ok(head.freeze())]).chain(input.rest());
        self.store.write(&key(&object, Part::Orig), body).await?;

        let (size, hash) = input.finish();
        let meta = Meta::new(&object, content_type, size, hash, Media::Files);
        if let Err(err) = self.finish(&object, &meta, token).await {
            self.store.clean_up(&object).await;
            return Err(err);
        }

        Ok(Uploaded {
            object,
            content_type,
            size,
            serves_orig: true,
            info: MediaInfo::File,
            repeated: None,
        })
    }
}

fn is_allowed(files: &Files, file: Option<&FileType>) -> bool {
    match (file, &files.allow) {
        (None, _) => files.unknown == Unknown::Allow,
        (Some(_), None) => true,
        (Some(file), Some(allow)) => allow.iter().any(|name| name == file.name),
    }
}
