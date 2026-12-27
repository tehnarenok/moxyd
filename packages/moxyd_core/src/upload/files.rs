use bytes::BytesMut;
use futures::{StreamExt, stream};
use moxyd_storage::{ObjectId, Part};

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
        mut input: Input,
    ) -> Result<Uploaded> {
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
        if let Err(err) = self.write_meta(&object, &meta).await {
            self.store.clean_up(&object).await;
            return Err(err);
        }

        Ok(Uploaded {
            object,
            content_type,
            size,
            serves_orig: true,
            info: MediaInfo::File,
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
