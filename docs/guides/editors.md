# Editors

Connect rust-analyzer to Subrosa, and format on save.

## Connect rust-analyzer

1. Put `sr` on the path of the editor process.
2. Configure project discovery, checks on save, and format on save. VS Code accepts these settings in
   `.vscode/settings.json`.

   ```json
   {
     "rust-analyzer.workspace.discoverConfig": {
       "command": ["sr", "editor", "project", "{arg}"],
       "filesToWatch": ["subrosa.toml", "subrosa.lock"],
       "progressLabel": "subrosa"
     },
     "rust-analyzer.check.overrideCommand": ["sr", "editor", "check", "{saved_file}"],
     "rust-analyzer.rustfmt.overrideCommand": ["sr", "fmt", "--stdin", "."]
   }
   ```

3. Open a member source file. Use **Go to Definition** on a function from another member.
4. Save a type error in that file. Check that the editor marks the line with the compiler diagnostic.

The discovery command supplies crate roots, dependency names, and build-script settings.
On save, rust-analyzer passes the file path to `sr editor check`. Subrosa checks the package that owns the file.
On macOS, **Go to Definition** follows a dependency alias or opens a generated function in the build script's `OUT_DIR`.
A type error in generated code points to the generated file. Change the generator or its input to correct the error.

## Format on save

`rust-analyzer.rustfmt.overrideCommand` makes rust-analyzer format through `sr fmt`. rust-analyzer runs the command in
the directory of the file, and `sr fmt --stdin .` formats the text as `sr fmt` formats that file. Turn on
`editor.formatOnSave` in the editor.

```console
$ printf 'fn main(){println!("hi");}\n' | sr fmt --stdin .
fn main() {
    println!("hi");
}
```

## Inspect a diagnostic

1. Open the package directory.
2. Run `sr editor check .` to read the compiler diagnostics on standard output.

## Check an unsaved buffer

1. Pass a JSON request with the file path and the signed 32-bit document version to `sr editor check`.
2. Write the exact buffer bytes to standard input, then close it.

   ```sh
   sr editor check '{"path":"src/main.rs","version":7}' < buffer.rs
   ```

3. Read one JSON object per line. Each record gives the absolute document path, version, and BLAKE3 digest with the prefix `b3:`.
4. Display a reply only when all three values match the current buffer.
5. Apply all edits in one `suggestions` group together. Each range counts bytes from zero and excludes its end.

A `rustc` record holds a compiler message and its machine-applicable suggestions for the buffer. A `diagnostic`
record holds a Subrosa diagnostic. The last record, `editor-check`, gives `passed`, also for a clean buffer.

The command checks the buffer in a private copy and keeps the saved file. When the check cannot keep the saved
workspace intact, it gives `SR5038` and no Rust diagnostic or fix. A generator that writes the saved file gives it, and
so does build-time code that reads a native fact of an unchanged input, such as its file ID. On Linux and Windows, an
action that must run build-time code or use the `rustflags` of the project gives it too. Write generated sources under
`OUT_DIR`. After `SR5038`, save the document and run `sr check`.

## Next

- [Agents](agent-workflows.md)
- [Other tools](reference/tools.md)
