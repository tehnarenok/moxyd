# moxyd_cli

The program `moxyd`. It reads the config, starts the server, and has commands for everything around it: checking and comparing configs, making keys and tokens, getting files back.

```sh
cargo install --locked --path packages/moxyd_cli
moxyd --help
```

| Command | |
|---|---|
| `moxyd serve` | Run the server. SIGTERM or Ctrl+C stops it after the running requests |
| `moxyd ping` | Exit code 0 if it is running |
| `moxyd config check [--connect]` | Find mistakes, and show what applies to each bucket and tenant. With `--connect` also try the storage |
| `moxyd config diff <old> <new>` | What does the new config break? For CI |
| `moxyd config sdk <issuer>` | Make the config of a backend for [`moxyd_sdk`](../moxyd_sdk/) |
| `moxyd key generate` | A new key for `encryption` or `issuers` |
| `moxyd token write \| read \| url` | Tokens and signed URLs by hand |
| `moxyd export <bucket> <dir>` | Decrypt all originals into files |

The config is `moxyd.yaml` in the current folder, or `--config <path>`, or the variable `MOXYD_CONFIG`.

## Logs, traces, metrics

Logs are JSON on stdout.

| Variable | |
|---|---|
| `RUST_LOG=moxyd=debug` | More details: every step, and why something was refused |
| `OTEL_EXPORTER_OTLP_ENDPOINT=http://collector:4317` | Send logs and traces to OpenTelemetry |
| `STDOUT_LOGS_FILTER=moxyd::metrics=trace` | Show the metrics as lines. They cannot be exported yet |

What is in them is in the [specification](SPEC.md#6-logs-spans-and-metrics).

## Tests

```sh
cargo test -p moxyd_cli
```

They run the real program with a folder as storage, also together with the SDK and with all [examples](../../examples/).

More: [specification](SPEC.md), [examples](../../examples/).
