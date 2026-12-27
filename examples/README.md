# Examples

Each folder has a config that works and a README with the commands to try it.

| Example | For |
|---|---|
| [family-archive](family-archive/) | Private photos and documents. Encrypted, nobody sees anything without a link from you |
| [public-images](public-images/) | Images of a blog or a shop. Everybody can see them, only you can upload |
| [users](users/) | An app with accounts: private documents and public avatars of each user, with a backend |
| [reverse-proxy](reverse-proxy/) | nginx in front of moxyd, for HTTPS |

Start with the one that is closest to yours, and change it. After every change, `moxyd config check` finds mistakes and shows what applies.

All of them store files in a folder, so you need nothing else to try them. For S3, only `storages` changes, see [family-archive](family-archive/#s3-instead-of-a-folder).
Every option is explained in the [specification](../SPEC.md#2-config).
