# Prepare an offline build

Confirm that the machine can build your project offline.

1. Start in a native project with a current lock. While online, fetch the sources and toolchain into the store.

   ```sh
   sr fetch --locked
   ```

2. Run the intended build before you disconnect. Keep the same targets, packages and features.

   ```sh
   sr build --locked --offline
   ```

3. Confirm that the build succeeds. On `SR7007`, fetch the named input online and repeat the offline build.

After you update Subrosa, repeat these steps before you disconnect.
A new index format can require fresh registry data. Keep the source archives in the store.

Subrosa also fetches locked tool sources from Git and registries.
Before you disconnect, run the [tool](lock-a-tool.md) offline.
If you declared ripgrep, run `sr tool run ripgrep --locked --offline -- --version`.

`--offline` controls Subrosa's network use. Build scripts and programs can have their own network requirements.

## Carry sources with the project

Reserve the vendor directory for Subrosa. It can replace Cargo or Subrosa vendor files.
Run `sr vendor --locked` to copy locked sources into the project. Review the directory and root `[vendor]` setting together.

The destination still needs a compiler and system tools.
A required audit can also need the registry index and an advisory snapshot.
Run the offline build there, even if the fetch succeeded.

[Require an audit](require-an-audit.md) · [Inspect disk use](disk-use.md)
