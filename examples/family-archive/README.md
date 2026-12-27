# Family archive

Photos and documents of one family. Files are encrypted before they are stored, and nobody can open them without a link or a cookie from you.

## Start

```sh
mkdir data

# Only once. See the warning below.
echo "MOXYD_KEY_1=$(moxyd key generate)" >> .env
echo "APP_SECRET=$(moxyd key generate)" >> .env
chmod 600 .env

set -a; . ./.env; set +a
moxyd serve
```

**Keep a copy of `.env` in a safe place, not next to `data`.** Without `MOXYD_KEY_1`, nobody can ever open the files again. A new key does not help.

## Upload

In a second terminal, after the same `set -a; . ./.env; set +a`:

```sh
# One photo
curl --data-binary @photo.heic "$(moxyd token write family images --url)"

# A whole folder, with one link that works for an hour
url=$(moxyd token write family images --url --many --lifetime 1h)
for photo in ~/Pictures/*.jpg; do
  curl --fail --data-binary @"$photo" "$url"; echo
done | tee -a uploaded.jsonl

# A document
curl --data-binary @passport.pdf "$(moxyd token write family files --url)"
```

Every answer has the `id` of the new object. **Keep the ids:** moxyd cannot list them yet, and it does not store the names of files.

## Look

An answer also has `url_template`. Sign it, and put `preview`, `screen` or `_orig` in the place of `{variant}`:

```sh
moxyd token url "http://localhost:8080/moxyd/family/images/<id>/{variant}"
```

The signature is for `preview` and `screen`. The original can contain the place where the photo was taken, so it needs a link of its own:

```sh
moxyd token url "http://localhost:8080/moxyd/family/images/<id>/_orig"
```

For a site, let a backend do this, see [users](../users/).

## Backup

Copy `data` and `.env`, to different places. To get all originals back as ordinary files:

```sh
moxyd export family ./photos
```

## S3 instead of a folder

Replace `storages` in [`moxyd.yaml`](moxyd.yaml) with the part that is commented out, and add both keys to `.env`. Then check that it can be reached:

```sh
moxyd config check --connect
```

## For real use

Put moxyd behind [a reverse proxy with HTTPS](../reverse-proxy/), and set `public_url` to its address.
