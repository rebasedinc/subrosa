# Check Rust on save in Zed

Run Subrosa on save in a native workspace that rust-analyzer already loads.

1. Confirm that Zed can find `sr`. In its project terminal, run `sr editor check` with a saved Rust file's path.
   A successful check can print nothing.
2. Merge the following setting into `.zed/settings.json`. Keep your other language server settings.

   ```json
   {
     "lsp": {
       "rust-analyzer": {
         "initialization_options": {
           "checkOnSave": true,
           "check": {
             "overrideCommand": ["sr", "editor", "check", "{saved_file}"]
           }
         }
       }
     }
   }
   ```

3. Restart the language server. In a test project, save a Rust file with a temporary type error.
   Confirm that the diagnostic appears. Undo the edit and save again. The diagnostic should disappear.

[Zed](https://zed.dev/docs/languages/rust) passes these settings to rust-analyzer.
[The save command](https://rust-analyzer.github.io/book/configuration.html#rust-analyzercheckoverridecommand) receives the absolute file path.
Other rust-analyzer tasks can still invoke Cargo.

To format with `sr fmt` when you save, add [this setting](use-the-editor.md#format-with-rust-analyzer) too.

If checks stop working, restore the previous setting. Run `sr editor check` with the same path to inspect the error.

To replace rust-analyzer with the Subrosa editor, follow [Use the Subrosa editor (preview)](use-the-editor.md).
