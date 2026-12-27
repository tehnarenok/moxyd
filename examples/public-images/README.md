# Public images

Images of a blog or a shop. Everybody can see them, only you can upload.

## Start

```sh
mkdir data
echo "EDITOR_SECRET=$(moxyd key generate)" >> .env   # only once
chmod 600 .env

set -a; . ./.env; set +a
moxyd serve
```

## Upload

In a second terminal, after the same `set -a; . ./.env; set +a`:

```sh
curl --data-binary @cover.png "$(moxyd token write blog images --url)"
```

## Use

Take `url_template` from the answer and replace `{variant}`:

```html
<!-- In a list: cut to a square -->
<img src="http://localhost:8080/moxyd/blog/images/<id>/small">

<!-- In an article: the whole image, at most 1600 pixels -->
<img src="http://localhost:8080/moxyd/blog/images/<id>/large">
```

- The browser gets WebP if it can show it, otherwise JPEG or PNG. With `/large.webp` it is always WebP.
- Browsers and CDNs keep an image for 30 days (`max_age`). An object never changes, so a new image always has a new URL.
- Files are not encrypted here, because everybody may see them anyway.
- Originals are not public. They can contain the place where a photo was taken.
