# sr store gc

Confirm [the store path and usage](store-stats.md) before you reclaim space with `sr --format json store gc`.

Confirm deletion authority for the whole store. Other workspaces can need the inputs again.
The default sweep removes unreferenced items and evicts older items toward the budget.
`--ci` is for a store that a CI job saves. It keeps what the last run of each build command used, also after a failure.
It removes a test program when the next job can reuse the pass of each of its tests. A test that runs links it again.
It returns after the files of each earlier command are on the disk, so the job can save the store at once.
A build command that the next 256 commands of its workspace do not repeat keeps nothing.
It removes each other item at any age. The budget then removes only blobs and sources.

Require exit 0. Report `gc.items` and byte counts `before`, `after`, `removed` and `waiting`.
Report `left` paths and `SR5022` separately. Do not delete those paths manually.
Check store usage again. Recheck any required [offline build](fetch.md).
