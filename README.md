# moxyd

A media proxy in front of S3 or a folder. It stores files and images, makes smaller versions of the images, and lets only the right people see them.

- **One program, one config file.** No database, no queue.
- **Images in the sizes you need.** JPEG, PNG, GIF, WebP and HEIC in, JPEG, PNG and WebP out. Only the sizes in your config are possible, so nobody can keep your server busy with others.
- **Private by default.** Access is a signed link, or a cookie that your backend makes itself, without asking moxyd.
- **Uploads go directly from the browser to moxyd,** not through your backend.
- **Encryption,** if you want it. Your S3 provider then cannot open the files.
- **S3 or a folder.** AWS, Cloudflare R2 and others that speak the same language.

It is made for a private family archive, and small enough for a pet project.

## Try it

You need [Rust](https://rustup.rs) and a C compiler.

```sh
git clone https://github.com/tehnarenok/moxyd
cd moxyd
cargo install --locked --path packages/moxyd_cli

cd examples/public-images
mkdir data
echo "EDITOR_SECRET=$(moxyd key generate)" > .env
set -a; . ./.env; set +a
moxyd serve
```

In a second terminal, in the same folder:

```sh
set -a; . ./.env; set +a
curl --data-binary @photo.jpg "$(moxyd token write blog images --url)"
```

The answer has a `url_template`. Open it in a browser with `small` or `large` in the place of `{variant}`.

More in [examples](examples/): a private archive with encryption, an app with users, and nginx in front.

## How it works

```mermaid
sequenceDiagram
    participant Page
    participant Backend
    participant moxyd
    participant Storage as S3 or folder

    Page->>Backend: I want to upload a photo
    Backend-->>Page: A link that works once
    Page->>moxyd: The photo
    moxyd->>Storage: Original and smaller versions
    moxyd-->>Page: Id of the photo
    Page->>Backend: Id of the photo
    Backend-->>Page: Page with a cookie
    Page->>moxyd: The small version, please
    moxyd->>Storage: Read
    moxyd-->>Page: The photo, small
```

The backend and moxyd share a secret, and never have to talk to each other. For Rust there is [an SDK](packages/moxyd_sdk/).

## Commands

| Command | |
|---|---|
| `moxyd serve` | Run the server |
| `moxyd ping` | Is it running? For health checks |
| `moxyd config check` | Find mistakes, and show what applies |
| `moxyd config diff` | What does a new config break? |
| `moxyd config sdk` | Make the config for a backend |
| `moxyd key generate` | Make a key for encryption or for a backend |
| `moxyd token` | Make links and tokens by hand |
| `moxyd export` | Get all originals back as ordinary files |

## Before real use

- **Keep a copy of the encryption key,** apart from the files. Without it they are lost.
- Put [a reverse proxy with HTTPS](examples/reverse-proxy/) in front.
- Make backups of the storage. moxyd does not do that.

## Not there yet

- Deleting: objects with a `ttl` cannot be read after it, but they still take up space.
- A list of objects. Your backend has to store the ids.
- Export of metrics. Logs and traces can be exported with OpenTelemetry.
- A release and a Docker image.

## Documentation

- [Examples](examples/) to start with
- [Specification](SPEC.md): every option, the HTTP API, tokens and how files are stored
- Each part has its own README and specification:

| Crate | |
|---|---|
| [`moxyd_cli`](packages/moxyd_cli/) | The program `moxyd` |
| [`moxyd_sdk`](packages/moxyd_sdk/) | For backends in Rust |
| [`moxyd_proxy`](packages/moxyd_proxy/) | HTTP |
| [`moxyd_core`](packages/moxyd_core/) | Access, uploads, variants |
| [`moxyd_image`](packages/moxyd_image/) | Resizing and formats |
| [`moxyd_storage`](packages/moxyd_storage/) | S3, folders, encryption |
| [`moxyd_auth`](packages/moxyd_auth/) | Tokens and signed URLs |
| [`moxyd_config`](packages/moxyd_config/) | The config file |
| [`moxyd_types`](packages/moxyd_types/) | What the others share |

## License

[Apache 2.0](LICENSE)
