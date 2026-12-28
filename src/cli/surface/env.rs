//! The environment variables that `sr` reads.

use super::EnvVar;

pub(super) const ENV: &[EnvVar] = &[
    EnvVar {
        name: "NO_COLOR",
        summary: "Disables color when set to a non-empty value",
    },
    EnvVar {
        name: "CLICOLOR_FORCE",
        summary: "Forces color when set to a non-empty value other than 0",
    },
    EnvVar {
        name: "COLUMNS",
        summary: "Overrides the detected terminal width",
    },
    EnvVar {
        name: "CI",
        summary: "When `true`, each build takes no incremental slot",
    },
    EnvVar {
        name: "GITHUB_ACTIONS",
        summary: "When `true`, human output writes each diagnostic as a GitHub annotation, and a step summary",
    },
    EnvVar {
        name: "GITHUB_STEP_SUMMARY",
        summary: "The file of the GitHub step summary that each command appends to",
    },
    EnvVar {
        name: "GITHUB_SHA",
        summary: "The commit that `sr query inventory github` names, with `GITHUB_REF` and `GITHUB_RUN_ID`",
    },
    EnvVar {
        name: "GITHUB_REF",
        summary: "The full ref of the commit that `sr query inventory github` names",
    },
    EnvVar {
        name: "GITHUB_RUN_ID",
        summary: "The identifier of the job that `sr query inventory github` names",
    },
    EnvVar {
        name: "GITHUB_WORKFLOW",
        summary: "With `GITHUB_JOB`, the correlator of the job that `sr query inventory github` names",
    },
    EnvVar {
        name: "GITHUB_JOB",
        summary: "With `GITHUB_WORKFLOW`, the correlator of the job that `sr query inventory github` names",
    },
    EnvVar {
        name: "SOURCE_DATE_EPOCH",
        summary: "The time that `sr query inventory` states, in seconds since the Unix epoch",
    },
    EnvVar {
        name: "https_proxy",
        summary: "The proxy of each `https` request, as curl reads it for Cargo. `HTTPS_PROXY` counts when it is unset",
    },
    EnvVar {
        name: "http_proxy",
        summary: "The proxy of each `http` request. Only the lower case counts, because a CGI server sets `HTTP_PROXY` from a request",
    },
    EnvVar {
        name: "all_proxy",
        summary: "The proxy of each request that `https_proxy` or `http_proxy` does not give. `ALL_PROXY` counts when it is unset",
    },
    EnvVar {
        name: "no_proxy",
        summary: "The hosts that each request reaches with no proxy. `NO_PROXY` counts when it is unset",
    },
    EnvVar {
        name: "SSL_CERT_FILE",
        summary: "On Linux, a PEM bundle of the roots that TLS trusts, in place of the bundle of the distribution",
    },
    EnvVar {
        name: "SSL_CERT_DIR",
        summary: "On Linux, the directories of the roots that TLS trusts, in place of the bundle of the distribution",
    },
    EnvVar {
        name: "HOME",
        summary: "The home directory of the user. On a Unix host, the configuration file and the default store are below it",
    },
    EnvVar {
        name: "XDG_CONFIG_HOME",
        summary: "On a Unix host other than macOS, the directory of the configuration file, in place of `~/.config`",
    },
    EnvVar {
        name: "XDG_CACHE_HOME",
        summary: "On a Unix host other than macOS, the directory of the default store, in place of `~/.cache`",
    },
    EnvVar {
        name: "APPDATA",
        summary: "On Windows, the directory of the configuration file",
    },
    EnvVar {
        name: "LOCALAPPDATA",
        summary: "On Windows, the directory of the default store",
    },
    EnvVar {
        name: "PSModuleAnalysisCachePath",
        summary: "On Windows, build tools receive the host path to the Windows PowerShell module cache",
    },
    EnvVar {
        name: "BROWSER",
        summary: "The program that `sr doc --open` starts with the path of the page, as Cargo does",
    },
    EnvVar {
        name: "DEVELOPER_DIR",
        summary: "On macOS, the developer directory of Xcode or of the Command Line Tools, as `xcrun` reads it",
    },
    EnvVar {
        name: "CARGO_HOME",
        summary: "The Cargo home directory. Import reads its configuration. Fetch and build check its sparse crates.io archives. The default is `.cargo` under `HOME` on Unix or `USERPROFILE` on Windows",
    },
    EnvVar {
        name: "CARGO_TARGET_DIR",
        summary: "The target directory of Cargo, also as `CARGO_BUILD_TARGET_DIR`. A trial in a Cargo checkout puts its \
                  output directory below it, in `.subrosa/`",
    },
    EnvVar {
        name: "RUSTUP_HOME",
        summary: "The directory of rustup. `sr import` reads its settings, and a build uses its sysroot of the locked \
                  release, also one of the minimal profile with no `rustfmt` or `clippy`. The default is `.rustup` \
                  under `HOME` on Unix or `USERPROFILE` on Windows",
    },
    EnvVar {
        name: "RUSTFLAGS",
        summary: "subrosa reads no flag of it, as it reads no variable of Cargo. A build stops when a flag asks for a check \
                  that the build does not make (SR4037), and it names each other flag in a warning (SR4004)",
    },
    EnvVar {
        name: "SUBROSA_ADMISSION",
        summary: "An absolute directory in place of the root of the machine admission of the user \
                  (`/tmp/sr-admission-v1-<uid>`, or `sr-admission-v1` in the local application data on Windows). The \
                  commands that name one root share one admission service for the CPU slots and the memory of the \
                  machine",
    },
    EnvVar {
        name: "SUBROSA_COORDINATOR",
        summary: "Set to `1` for each versioned `sr editor check` to keep a shared compile running when one client \
                  leaves",
    },
    EnvVar {
        name: "SUBROSA",
        summary: "Set for an extension: the path of the subrosa that runs it",
    },
    EnvVar {
        name: "SUBROSA_ROOT",
        summary: "Set for an extension: the root of the project of the working directory. Unset outside a project",
    },
    EnvVar {
        name: "SUBROSA_CARGO_REPORT",
        summary: "Set for build-time code: subrosa as `$CARGO` writes each query of Cargo that it answers to this file",
    },
    EnvVar {
        name: "SUBROSA_TOOLCHAIN_CARGO",
        summary: "Set for build-time code: the Cargo of the toolchain, which takes each command that subrosa as `$CARGO` \
                  does not answer",
    },
    EnvVar {
        name: "CARGO_REGISTRY_TOKEN",
        summary: "The token of `crates-io`, as Cargo reads it. It comes before the credential provider of the \
                  registry. No child of a build or a test sees it",
    },
    EnvVar {
        name: "CARGO_REGISTRIES_<NAME>_TOKEN",
        summary: "The token of the registry `<name>`, in upper case with each `-` as `_`, as Cargo reads it. It comes \
                  before the credential provider of the registry. No child of a build or a test sees it",
    },
    EnvVar {
        name: "RUST_BUILD_FACTS",
        summary: "Set for build-time code: a JSON file with the facts of its action, which its key holds: the \
                  package, the unit, each direct dependency, and the closure",
    },
    EnvVar {
        name: "RUSTC_WRAPPER",
        summary: "Set to an empty value for each test process, so a Cargo that the test starts runs no wrapper of \
                  rustc. The server of a wrapper would keep the temporary directory of the test, which subrosa removes",
    },
    EnvVar {
        name: "SUBROSA_REMOTE_BLOBS",
        summary: "The endpoint that holds the blobs of the team store, when `remote` names a store of records only",
    },
    EnvVar {
        name: "SUBROSA_ADVISORY_SIGNING_KEY",
        summary: "The separate Ed25519 seed for `sr audit --publish-advisories` in trusted CI, in 64 lowercase hexadecimal digits",
    },
    EnvVar {
        name: "SUBROSA_REVIEW_SIGNING_KEY",
        summary: "The separate Ed25519 seed for `sr audit --sign-review` in 64 lowercase hexadecimal digits",
    },
    EnvVar {
        name: "SUBROSA_REMOTE_SIGNING_KEY",
        summary: "The signing seed of `sr store publish`: 64 hexadecimal digits",
    },
    EnvVar {
        name: "SUBROSA_OCI_TOKEN",
        summary: "The bearer token for a team store in an OCI registry",
    },
    EnvVar {
        name: "SUBROSA_AZURE_TOKEN",
        summary: "The access token for a team store in Azure Blob Storage",
    },
    EnvVar {
        name: "SUBROSA_GCS_TOKEN",
        summary: "The access token for a team store in Google Cloud Storage",
    },
    EnvVar {
        name: "AWS_ACCESS_KEY_ID",
        summary: "With `AWS_SECRET_ACCESS_KEY`, signs each request to a team store in Amazon S3. A read needs neither",
    },
    EnvVar {
        name: "AWS_SECRET_ACCESS_KEY",
        summary: "The secret key of `AWS_ACCESS_KEY_ID`",
    },
    EnvVar {
        name: "AWS_SESSION_TOKEN",
        summary: "The session token of temporary AWS credentials for a team store in Amazon S3",
    },
    EnvVar {
        name: "AWS_REGION",
        summary: "The region of a team store in Amazon S3. Without it, `AWS_DEFAULT_REGION` gives the region, then \
                  `us-east-1`",
    },
    EnvVar {
        name: "AWS_DEFAULT_REGION",
        summary: "The region of a team store in Amazon S3 when `AWS_REGION` is not set",
    },
];
