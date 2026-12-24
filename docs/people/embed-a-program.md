# Embed a program

Build a program and the crate that embeds or starts it with one command.

1. List the program in the manifest of that crate. This entry takes the binary `guest` of the workspace package `guest`:

   ```toml
   [deps]
   guest = { artifact = "bin:guest" }
   ```

   In a `Cargo.toml`, write `guest = { path = "../guest", artifact = "bin:guest" }` below `[dependencies]`.
   Cargo itself accepts such an entry only on nightly with `-Z bindeps`.

2. Read the path of the program in the code of the crate:

   ```rust
   static GUEST: &[u8] = include_bytes!(env!("CARGO_BIN_FILE_GUEST"));
   ```

3. Run `sr build`. After each edit of `guest`, the next build embeds the new program.

## Start the program in a build script

Use `[build-deps]`, or `[build-dependencies]` in a `Cargo.toml`. Subrosa then builds the program for your machine.
Read the variable while the script runs. As with Cargo, `env!` does not find it there.

```rust
let guest = std::env::var("CARGO_BIN_FILE_GUEST").unwrap();
```

## Find the variable

An entry `tool = { member = "codec-tool", artifact = "bin:codec-tool" }` gives `CARGO_BIN_FILE_TOOL_codec-tool`.
`TOOL` is the name of the entry in capitals, with `_` for `-`. `codec-tool` is the name of the binary.
When both names are equal, `CARGO_BIN_FILE_CODEC_TOOL` is enough. `CARGO_BIN_DIR_TOOL` is the directory of the binary.
After a wrong name, a note of `SR5003` gives the names that the crate gets.

For another name, add one line: `const CODEC: &str = env!("CARGO_BIN_FILE_TOOL_codec-tool");`.
