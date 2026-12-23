# Subrosa Rust (Preview) for Zed

This extension starts `sr lsp`, the editor preview of Subrosa, for Rust files. It is a beta.

1. Install `sr` 0.4.0 or later from the [Subrosa releases](https://github.com/rebasedinc/subrosa/releases).
2. Install the extension **Subrosa Rust (Preview)** from the Zed extensions.
3. Zed starts rust-analyzer for Rust by default. To use Subrosa in its place, add this to `settings.json`:

   ```json
   { "languages": { "Rust": { "language_servers": ["subrosa", "!rust-analyzer", "..."] } } }
   ```

4. Save a Rust file once. Navigation, hover, completion, signature help, inlay hints and rename need `rustc-dev`: run
   `rustup component add rustc-dev`, or add `rustc-dev` to `components` in the `[toolchain]` table of `subrosa.toml`.
5. To show inlay hints, add `"inlay_hints": { "enabled": true }` to `settings.json`.

To use another `sr`, set `lsp.subrosa.binary.path` in `settings.json`. A missing `sr` shows where to get it.
Zed updates the extension. Run `sr self update` to update `sr`, which gives most of the improvements.
Report problems in the [Subrosa issues](https://github.com/rebasedinc/subrosa/issues).
