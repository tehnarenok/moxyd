# Reverse proxy

moxyd speaks only plain HTTP. For the internet it needs something in front that does HTTPS. [`nginx.conf`](nginx.conf) is one server for it: replace `media.example.com` and the paths of the certificate.

In the config of moxyd:

```yaml
server:
  listen: 127.0.0.1:8080
  public_url: { base: "https://media.example.com" }
```

With any other reverse proxy, check the same four things:

| What | Why |
|---|---|
| **It receives an upload completely before it passes it on.** nginx does this by default. In Caddy and Traefik it has to be turned on | Otherwise slow clients take up the places for uploads in moxyd |
| **Its limit for a body is not below `max_size`** in your config | nginx refuses everything above 1 MiB by default |
| **It waits longer than `limits.variant_wait`**, 50 seconds by default | An image that is made for the first time can take a while. If you raise one, raise both |
| **Its log has no query** | The query of an upload has a token, and the one of a private image has a signature |

A CDN in front is fine too. For private objects, `cdn: revalidate` lets it keep copies but ask moxyd each time. Read [this part](../../SPEC.md#private-objects-behind-a-cdn) first.
