# Linux benchmark transport

The optional sessions use a benchmark build of
`e6185f231233c64b1dd15a2b37309f8421637404`. Two preflight failures
occurred before the first optional session.

1. The host rejects creation of Unix stream sockets with EPERM, even
   outside the worker. The original executable could not start a daemon.
   The worker's network restrictions remain in effect. The build script
   emits a temporary Cargo input tree from the exact Git objects, substituting
   only the Unix `link` module in `daemon.rs`. It connects clients and
   the per-repository daemon with local named pipes under the same private
   temporary directory. The daemon lifetime, messages, symbol code, cache
   policy and indexing logic are unchanged. Pipes and helper processes live
   for at most one isolated session. This Linux-only adapter assumes a fresh
   private directory and is unsuitable for an installation shared by users.
2. Pyright 1.1.407 did not start workspace indexing when the client
   advertised workspace folders. A trace showed initialization and capability
   registration, then no workspace configuration request or file count. The
   first query timed out after 100 seconds. For the Pyright subprocess launched
   by the optional executable, a stdio adapter forwards the messages and sends
   one additional `workspace/didChangeConfiguration` with empty settings after
   `initialized`. Responses pass through unchanged. The system-wide language
   servers and the directly callable programs are identical across arms.

The SHA-256 values for the tested artifacts are

| Artifact | SHA-256 |
| --- | --- |
| Original executable, preflight only | `4bac9fefe53937f45f264f30ed61b4de7058d161418f6b1010aa1085985b4cc6` |
| Named pipe executable | `210cff71756cb8cba9f68c20537973ae7aa004cfa23068bb33be70769131099c` |
| Pyright adapter | `d1664fde4b32b3e8dd59aabd2eec64c0ea5ab2289256d2e1ff39189ee50dee49` |
| Invocation logger | `5a18ad0e56c76717d24ae6119dc62c17372dd74872019f2937492fd8f3d00fa2` |

For reproduction use Rust 1.100.1, the pinned checkout and a populated
Cargo cache (`cargo fetch --locked` from that checkout). From the
benchmark directory run

```sh
python3 -B transport/build.py "$SOURCE" "$FIXTURES/build"
sha256sum "$FIXTURES/build/release/st" | cut -d' ' -f1 > "$FIXTURES/binary.sha256"
python3 -B preflight.py "$FIXTURES" --binary "$FIXTURES/build/release/st"
```

All 13 upstream integration tests passed with `ST_TEST_BINARY` pointing
at the pipe executable. The integration harness uses a mock server.
The live preflight additionally requires at least one independently
identified use from each pinned checkout and verifies its wrapper event.
Passing that check does not establish completeness of a reference list.

The estimates apply to the adapted executable with this configuration.
The stock binary received zero model runs. Any adapter startup overhead
is included in observed times, and there is no estimate of the overhead
relative to working native sockets.
