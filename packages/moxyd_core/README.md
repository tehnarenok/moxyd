# moxyd_core

Everything that is moxyd, but not HTTP: who may do what, how an upload is stored, and how a variant of an image is found or made.

- **Access** is checked before anything is read. Every function that a client can reach needs credentials.
- **An upload is stored completely or not at all.** If the client goes away in the middle, nothing is left.
- **A missing variant is made once,** however many ask for it at the same time.
- **Memory has limits.** If there is too much to do, new work waits or is refused, and the server goes on.

It puts together [`moxyd_auth`](../moxyd_auth/), [`moxyd_storage`](../moxyd_storage/) and [`moxyd_image`](../moxyd_image/). The entry point is `Core`, and [`moxyd_proxy`](../moxyd_proxy/) is what uses it.

## Tests

```sh
cargo test -p moxyd_core
cargo test -p moxyd_core --features internals --test memory --test memory_tiff   # does the memory stay within the limits?
```

More: [specification](SPEC.md).
