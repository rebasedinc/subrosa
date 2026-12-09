# Independent check of dependency-free roots

Linux x64 checked fixed crate versions whose crates.io index entries declare zero dependencies of any kind.
Each batch used the original, complete index files for those crates. Each resolver used all root features.
The roots have no declared dependencies to obtain from other crate files. The index revision was `3b9c6b16b3e4b64d7fcdda050f91664b9479204e`.

The run checked **22,800 distinct roots**. subrosa resolved 22,800. Cargo resolved 22,800.
The complete-index campaign reported the same outcome for all 22,800 names and versions.

| Result | Roots |
| --- | ---: |
| equal | 22,800 |

[Per-crate results](independent-roots.csv.gz) · [Complete-index comparison](README.md)
