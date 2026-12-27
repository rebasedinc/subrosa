# sr query config

Inspect effective settings with `sr --format json query config --explain` before changing the environment or store.

Keep the original directory, environment and `--set` overrides. Require exit 0.
Read `config.key`, `value` and `origin`. Check `store`, `index` and `offline` before fetching or deleting data.
Redact private paths and endpoints when sharing output.

## Set a key for one run

`--set KEY=VALUE` takes a key of the machine configuration with a plain value, such as `--set store=/tmp/store`.
It also takes each key of the root `subrosa.toml` with a TOML value, such as `--set 'lints.warnings="deny"'` or `--set 'profile.dev.cfg=["loom"]'`.
It changes no file, and it replaces no table. The JSON output starts with a `config` record for each such key, with `origin="--set"`.
A key that needs another lock is an error (`SR6008`). `sr export` and `sr tool` take no key of the manifest.

On `SR1001`, inspect the named configuration file. On `SR1016`, check the setting name and the quotes of the value.
