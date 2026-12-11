# Output and diagnostics

`sr` writes results to standard output, and human status and diagnostics to standard error. A script or an agent can read
the results and show the rest.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Failure |
| 2 | Usage error |
| 130 | Interrupted |

Programs started by `sr run` can return their own exit codes.

## JSON

`--format json` writes one JSON object per line to standard output. The `type` field names each record. A build
reports each action as it ends:

```console
$ sr --format json build
{"type":"event","operation":"d544de5cf8ee4065-18f0092ad2a75918-59ad-0","generation":1,"sequence":3,"event":"end","action":0,"attempt":1,"crate":"build-script-build","reason":"reused","duration":0}
```

Check the exit code as well. A failure can stop a command before it writes a record. [Run Subrosa from an agent](../agent-workflows.md)

## Diagnostics

Each problem has a code, such as `SR1010`. In a terminal, a failed command ends with
`Run sr explain SR#### for the explanation.` `sr explain <code>` prints the cause and the correction:

```console
$ sr fmt
error[SR1010]: `/home/you/semver` is a Cargo project with no `subrosa.toml`
  = help: run `sr import` to write native manifests beside the Cargo files
```

To report a problem in Subrosa, run `sr report <code>`. It prints the report and a link. Nothing leaves the machine
until you open the link. [Diagnostic codes](../reference/codes.md)
