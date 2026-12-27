# App with users

Each user has private documents and a public avatar. Your backend knows who is logged in and gives out access. Files go directly from the browser to moxyd.

| Tenant | Who can see it | Lives |
|---|---|---|
| `documents/<user id>` | Only with a cookie or a link from the backend | Forever |
| `reports/<user id>` | The same | 7 days |
| `avatars/<user id>` | Everybody | Forever |

## Start

```sh
mkdir data
echo "MOXYD_KEY_1=$(moxyd key generate)" >> .env      # only once, and keep a copy
echo "BACKEND_SECRET=$(moxyd key generate)" >> .env
chmod 600 .env

set -a; . ./.env; set +a
moxyd serve
```

## Backend

The backend needs two things: the same `BACKEND_SECRET`, and a file that says what it may do. The file has no secret, so it can be committed:

```sh
moxyd config sdk backend > moxyd-sdk.json
```

With [`moxyd_sdk`](../../packages/moxyd_sdk/) for Rust:

```rust
let moxyd = Moxyd::new(Settings {
    config: Config::from_json(include_str!("../moxyd-sdk.json"))?,
    secret: Secret::from_base64(&env::var("BACKEND_SECRET")?)?,
    cookie_domain: None,
    endpoint: Some("http://localhost:8080".into()),
})?;
let app = moxyd.bucket("app")?;

// The id comes from the session, never from the request.
let avatar = app.tenant_value("avatars", &user.id)?;
let documents = app.tenant_value("documents", &user.id)?;

// 1. The page asks for a link to upload, which works once.
let url = avatar.upload_url(MediaType::Images, None, Duration::from_secs(300))?;

// 2. The page sends the id of the new image back. Store it.
let object = avatar.object(MediaType::Images, id)?;
if !object.exists().await? {
    return Err(BadRequest);
}

// 3. A cookie, so that <img> works for private documents too.
let cookie = moxyd.cookie([&documents], Duration::from_secs(3600))?;
response.headers_mut().append(SET_COOKIE, cookie.parse()?);
```

In the page:

```js
const answer = await fetch(uploadUrl, { method: "POST", body: file });
const { id, url_template } = await answer.json();
image.src = url_template.replace("{variant}", "small");
```

Another language: tokens and signatures are described in the [specification](../../SPEC.md#6-authorization), with test vectors.

## Try it without a backend

```sh
curl --data-binary @me.jpg "$(moxyd token write app/avatars/1 images --url)"
curl --data-binary @contract.pdf "$(moxyd token write app/documents/1 files --url)"
```

## Good to know

- **Change a `ttl`, a tenant or a key only after looking at what it breaks:** `moxyd config diff old.yaml moxyd.yaml`.
- After 7 days, reports cannot be read any more, but they still take up space: removing them comes in v2.
- For the cookie, the site and moxyd need the same host or a common parent domain, such as `app.example.com` and `media.example.com`. Then set `cookie_domain`.
