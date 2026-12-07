# The source of `trybuild.rs`

`trybuild.rs` is a port of `src/normalize.rs` of trybuild 1.0.122, by David Tolnay
(<https://github.com/dtolnay/trybuild>, commit `3f6a32437cf608d28fb2eda2d8c3e9c0dfc06ff3`). Each file of
`tests/fixtures/trybuild/` is a copy of the file of the same name in `src/tests/` of that commit.

trybuild is under MIT OR Apache-2.0. subrosa takes the port and the copies under the MIT license. `LICENSE-MIT` beside
this file holds its notice.

Port each new release of trybuild: compare its `src/normalize.rs` and `src/tests/` with this commit, add each new
normalization at the end of `ALL`, copy each new case, and then change the version and the commit in this file.
