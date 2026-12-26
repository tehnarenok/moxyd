# moxyd_image: images in separate processes

Status: draft, 2026-12-26. Planned after v1. Until then images are processed on threads, as described in [`SPEC.md`](SPEC.md).

**Goal:** process images from strangers safely.

| | Threads (v1) | Processes |
|---|---|---|
| Memory | Estimated. A hostile image can use about twice as much | Limited by the operating system |
| Codec runs out of memory, overflows the stack or crashes | The whole server ends | One image fails |
| Client is gone, codec hangs | Runs until the end of the current step | Killed at once |
| Codec is exploited | Has the S3 and encryption keys and images of others | Has one image |

A hard limit inside one process is not possible in stable Rust: a failed allocation ends the process, and an allocator must not panic.

The API of `ImageProcessor` does not change.

## 1. Overview

```
moxyd                                          moxyd image-worker
queue, memory and job gates                    (same binary, hidden command)
start the process            ── stdin ──>      job, then the image
                             <── stdout ──     "decoded", then each result
wait for the exit, release the permits
```

- **One process per image.** It exits when the job is done. Every job starts with clean memory, and an exploited codec never sees the next image.
- Data goes through pipes, not files. Files would put images from encrypted buckets on the disk unencrypted, and would be left behind after a crash.
- The gates of `SPEC.md`, section 4, stay as they are. The header is still read and checked in the main process, before a worker is started. This is the only parsing that is left there, and it must stay small.
- Starting a process and sending 5 MiB took 5 ms in a test on Linux, 20 MiB took 19 ms. Processing takes 70–700 ms.

## 2. Memory

```
limit of a worker = 2 × estimate + size of the source file + base
```

- `estimate` is the one of the memory gate. Real photos stay below it, a hostile image reached about twice as much. `base` is what an idle worker needs, measured and kept as a constant.
- All workers together therefore never use more than `2 × max_memory + max_jobs × (max_size + base)`.
- The worker sets the limit itself, before it reads the image: `RLIMIT_AS` on Linux. It also sets `RLIMIT_CORE` to 0, so that no image ends up in a core dump.
- After decoding, the worker first lowers its limit to the memory that it still needs, then sends "decoded". Only then does the main process return the rest of the permit.
- Results are counted in the main process as in `SPEC.md`: each keeps its part of the permit until it is dropped.
- The main process frees its copy of the source as soon as it is written.
- **macOS** does not enforce such a limit reliably. There the other advantages remain, but memory is only estimated. This is accepted, because macOS is used for development.

## 3. Protocol

Frames in both directions: `kind u8 | length u32 BE | data`. Both sides are the same binary, so the format has no versions and is not public.

| Direction | Frame | Data |
|---|---|---|
| to the worker | `Job` | Memory limit and outputs, as JSON |
| to the worker | `Source` | The image |
| from the worker | `Decoded` | Memory that is still needed |
| from the worker | `Image` | Index, width, height and the encoded result |
| from the worker | `Failed` | Index or the whole job, kind of the error, message |
| from the worker | `Done` | |

**The main process does not trust the worker**, because a codec in it may be exploited:

- lengths are checked before memory is allocated: a result may not be larger than the memory limit of the job;
- an unknown kind, a wrong or repeated index, or more frames than outputs ends the job and kills the worker;
- `stderr` is read up to 4 KiB, the rest is dropped.

## 4. The process

- Started from its own executable with the argument `image-worker`. The library offers `run_worker()`, `moxyd_cli` calls it before anything else: no config, no logging, no Tokio.
- **The environment is empty**, because it contains the keys. No other file descriptors are inherited.
- Lower priority, as the threads have now.
- It is killed when the caller goes away, after `job_timeout`, and when `ImageProcessor` is dropped. On Linux it also ends with the main process (`PR_SET_PDEATHSIG`).
- The main process always waits for the exit, so that no zombies remain, and releases the permits only after it.

New option in `image_processing`:

```yaml
job_timeout: 60s         # longest time for one image, without waiting in the queue
```

## 5. Errors

| What happened | Error |
|---|---|
| `Failed` frame | The error in it |
| Ended by a signal, `stderr` says that an allocation failed | `TooLarge` |
| Ended by any other signal, or exited without `Done` | `InvalidImage` |
| `job_timeout` | `InvalidImage` |
| The process cannot be started | A new error, `Worker`. HTTP 500, not the fault of the client |

Results that were complete before the end are still delivered. Every signal and timeout is logged, with the format and size of the image.

## 6. Tests

- All tests of `SPEC.md` pass with processes, and the results are identical to those of threads.
- A worker that allocates above its limit, overflows its stack, aborts, hangs or sends broken frames: the job fails with the right error, the next one works, all permits are free, no process is left.
- Dropping the future or the result ends the process.
- The worker sees no environment variables and no other file descriptors.
- Noise in WebP at quality 90, the worst case known, stays below the limit or fails with `TooLarge`.
- Measured peak memory of all workers stays below the formula of section 2.

## 7. Later

- Keep one started worker waiting for the next image. It saves only the start, about 1 ms for a tiny program, so measure it first with the real binary.
- Restrict system calls on Linux (seccomp, Landlock): a worker needs only memory and its two pipes.
