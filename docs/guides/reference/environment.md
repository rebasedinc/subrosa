# Environment variables

subrosa writes this page from its surface table (`sr debug reference environment`). It gives each variable that `sr` reads, and each variable that it sets for an extension, for build-time code, or for a test.

| Variable | What it does |
| --- | --- |
| `NO_COLOR` | Disables color when set to a non-empty value. |
| `CLICOLOR_FORCE` | Forces color when set to a non-empty value other than 0. |
| `COLUMNS` | Overrides the detected terminal width. |
| `CI` | When `true`, each build takes no incremental slot. |
| `GITHUB_ACTIONS` | When `true`, human output writes each diagnostic as a GitHub annotation, and a step summary. |
| `GITHUB_STEP_SUMMARY` | The file of the GitHub step summary that each command appends to. |
| `GITHUB_SHA` | The commit that `sr query inventory github` names, with `GITHUB_REF` and `GITHUB_RUN_ID`. |
| `GITHUB_REF` | The full ref of the commit that `sr query inventory github` names. |
| `GITHUB_RUN_ID` | The identifier of the job that `sr query inventory github` names. |
| `GITHUB_WORKFLOW` | With `GITHUB_JOB`, the correlator of the job that `sr query inventory github` names. |
| `GITHUB_JOB` | With `GITHUB_WORKFLOW`, the correlator of the job that `sr query inventory github` names. |
| `SOURCE_DATE_EPOCH` | The time that `sr query inventory` states, in seconds since the Unix epoch. |
| `https_proxy` | The proxy of each `https` request, as curl reads it for Cargo. `HTTPS_PROXY` counts when it is unset. |
| `http_proxy` | The proxy of each `http` request. Only the lower case counts, because a CGI server sets `HTTP_PROXY` from a request. |
| `all_proxy` | The proxy of each request that `https_proxy` or `http_proxy` does not give. `ALL_PROXY` counts when it is unset. |
| `no_proxy` | The hosts that each request reaches with no proxy. `NO_PROXY` counts when it is unset. |
| `SSL_CERT_FILE` | On Linux, a PEM bundle of the roots that TLS trusts, in place of the bundle of the distribution. |
| `SSL_CERT_DIR` | On Linux, the directories of the roots that TLS trusts, in place of the bundle of the distribution. |
| `HOME` | The home directory of the user. On a Unix host, the configuration file and the default store are below it. |
| `XDG_CONFIG_HOME` | On a Unix host other than macOS, the directory of the configuration file, in place of `~/.config`. |
| `XDG_CACHE_HOME` | On a Unix host other than macOS, the directory of the default store, in place of `~/.cache`. |
| `APPDATA` | On Windows, the directory of the configuration file. |
| `LOCALAPPDATA` | On Windows, the directory of the default store. |
| `PSModuleAnalysisCachePath` | On Windows, build tools receive the host path to the Windows PowerShell module cache. |
| `BROWSER` | The program that `sr doc --open` starts with the path of the page, as Cargo does. |
| `DEVELOPER_DIR` | On macOS, the developer directory of Xcode or of the Command Line Tools, as `xcrun` reads it. |
| `CARGO_HOME` | The Cargo home directory. Import reads its configuration. Fetch and build check its sparse crates.io archives. The default is `.cargo` under `HOME` on Unix or `USERPROFILE` on Windows. |
| `CARGO_TARGET_DIR` | The target directory of Cargo, also as `CARGO_BUILD_TARGET_DIR`. A trial in a Cargo checkout puts its output directory below it, in `.subrosa/`. |
| `RUSTUP_HOME` | The directory of rustup. `sr import` reads its settings, and a build uses its sysroot of the locked release, also one of the minimal profile with no `rustfmt` or `clippy`. The default is `.rustup` under `HOME` on Unix or `USERPROFILE` on Windows. |
| `RUSTFLAGS` | subrosa reads no flag of it. A build warns when it is set (SR4004), and names the home of each flag. |
| `SUBROSA_ADMISSION` | An absolute directory in place of the root of the machine admission of the user (`/tmp/sr-admission-v1-<uid>`, or `sr-admission-v1` in the local application data on Windows). The commands that name one root share one admission service for the CPU slots and the memory of the machine. |
| `SUBROSA` | Set for an extension: the path of the subrosa that runs it. |
| `SUBROSA_ROOT` | Set for an extension: the root of the project of the working directory. Unset outside a project. |
| `SUBROSA_CARGO_REPORT` | Set for build-time code: subrosa as `$CARGO` answers a query of Cargo, or writes its arguments to this file and fails. |
| `CARGO_REGISTRY_TOKEN` | The token of `crates-io`, as Cargo reads it. It comes before the credential provider of the registry. No child of a build or a test sees it. |
| `CARGO_REGISTRIES_<NAME>_TOKEN` | The token of the registry `<name>`, in upper case with each `-` as `_`, as Cargo reads it. It comes before the credential provider of the registry. No child of a build or a test sees it. |
| `RUST_BUILD_FACTS` | Set for build-time code: a JSON file with the facts of its action, which its key holds: the package, the unit, each direct dependency, and the closure. |
| `RUSTC_WRAPPER` | Set to an empty value for each test process, so a Cargo that the test starts runs no wrapper of rustc. The server of a wrapper would keep the temporary directory of the test, which subrosa removes. |
| `SUBROSA_REMOTE_BLOBS` | The endpoint that holds the blobs of the team store, when `remote` names a store of records only. |
| `SUBROSA_REMOTE_SIGNING_KEY` | The signing seed of `sr store publish`: 64 hexadecimal digits. |
| `SUBROSA_OCI_TOKEN` | The bearer token for a team store in an OCI registry. |
| `SUBROSA_AZURE_TOKEN` | The access token for a team store in Azure Blob Storage. |
| `SUBROSA_GCS_TOKEN` | The access token for a team store in Google Cloud Storage. |
| `AWS_ACCESS_KEY_ID` | With `AWS_SECRET_ACCESS_KEY`, signs each request to a team store in Amazon S3. A read needs neither. |
| `AWS_SECRET_ACCESS_KEY` | The secret key of `AWS_ACCESS_KEY_ID`. |
| `AWS_SESSION_TOKEN` | The session token of temporary AWS credentials for a team store in Amazon S3. |
| `AWS_REGION` | The region of a team store in Amazon S3. Without it, `AWS_DEFAULT_REGION` gives the region, then `us-east-1`. |
| `AWS_DEFAULT_REGION` | The region of a team store in Amazon S3 when `AWS_REGION` is not set. |
| `SUBROSA_STORE` | Sets the configuration key [`store`](configuration.md). |
| `SUBROSA_REMOTE` | Sets the configuration key [`remote`](configuration.md). |
| `SUBROSA_REMOTE_REQUIRED` | Sets the configuration key [`remote-required`](configuration.md). |
| `SUBROSA_VERIFY_SAMPLE` | Sets the configuration key [`verify-sample`](configuration.md). |
| `SUBROSA_REMOTE_STAGE` | Sets the configuration key [`remote-stage`](configuration.md). |
| `SUBROSA_JOBS` | Sets the configuration key [`jobs`](configuration.md). |
| `SUBROSA_GENERATED_PATHS` | Sets the configuration key [`generated-paths`](configuration.md). |
| `SUBROSA_INDEX` | Sets the configuration key [`index`](configuration.md). |
| `SUBROSA_DIST` | Sets the configuration key [`dist`](configuration.md). |
| `SUBROSA_RELEASES` | Sets the configuration key [`releases`](configuration.md). |
| `SUBROSA_TLS_ROOTS` | Sets the configuration key [`tls-roots`](configuration.md). |
| `SUBROSA_NET_DRIVER` | Sets the configuration key [`net-driver`](configuration.md). |
| `SUBROSA_STORE_SIZE` | Sets the configuration key [`store-size`](configuration.md). |
| `SUBROSA_STORE_FREE` | Sets the configuration key [`store-free`](configuration.md). |
| `SUBROSA_PUBLISH_WAIT` | Sets the configuration key [`publish-wait`](configuration.md). |
| `SUBROSA_OFFLINE` | Sets the configuration key [`offline`](configuration.md). |
