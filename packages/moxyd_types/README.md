# moxyd_types

The few things that at least two other crates need, and nothing else:

| | |
|---|---|
| `ObjectId`, `Tenant`, `MediaType` | What names an object |
| `is_name`, `is_value` and others | The rules for these names |
| `UrlVariant`, `Tile` | What a variant is called in a URL, such as `small.webp` or `zoom@2_1_0.webp` |
| `Parameter`, feature `pattern` | What a tenant is divided by, such as a user id |
| `units`, feature `serde` | Sizes and durations in the config, such as `10MiB` and `90d` |
| `metric!`, `metrics` | Recording metrics with `tracing` |

You do not need it directly. The other crates export the types that you see in them.
