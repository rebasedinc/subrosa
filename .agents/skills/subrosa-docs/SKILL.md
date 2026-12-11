---
name: subrosa-docs
description: Write and verify Subrosa release guides, Fumadocs pages, benchmark explanations, and Markdown for coding agents when the public interface changes.
---

# Subrosa documentation

Start with the command a Rust developer wants to run or the decision they need to make.

## Choose the owner

- Maintain portable instructions in `docs/guides/`. The release sync maps their Markdown to website routes through `src/lib/release-guides.ts` in `subrosa-web`.
- Edit website introductions, workflow summaries, navigation, and benchmark presentation in `subrosa-web`. Check the published route before changing a title or anchor.
- Generate command help, diagnostic codes, machine configuration, environment variables, and manifest keys with the release executable. The tables in `src/cli/surface/` own these topics.
- Keep each performance figure with its measured revision, host, workload, comparator, sample count, and raw record. Distinguish a missing pair from a tie.

## Write for the reader

Use **Subrosa** for the product, `sr` for the executable, and **Cargo** for Cargo. Preserve exact spelling in output and identifiers.
A *trial* reads a Cargo workspace. An *import* writes native manifests and locks. An *export* writes Cargo files.
The *store* holds shared results. A reused build action and a reused test pass count different work.

1. Give the page one purpose. A tutorial ends with an observable result. A guide solves an existing project problem.
2. Explain a concept through a decision the reader faces. Put flags, defaults, and limits in searchable reference pages.
3. Follow the repository writing rules. Use active verbs, one idea per sentence, and numbered steps for procedures.
4. Put the required directory, tools, files, and permissions before the command that needs them.
5. Show captured output. Identify excerpts and machine-specific values. Explain how the reader recognizes success and what changed on disk.
6. Give people terminal examples. Give agents JSON Lines, field names, exit handling, and the conditions for stopping.
7. Preserve useful headings and source links. Give an MDX chart or interactive example a readable Markdown equivalent.

## Verify after writing

1. Read each changed journey from its public entry page. Follow its links as a first-time reader.
2. Check the frozen executable's revision. Compare flags, keys, output fields, host limits, and diagnostic codes with its help, implementation, and tests.
3. Exercise the procedure in a disposable workspace. Check exit status, files, and outputs. For migration, validate the export with stock Cargo.
4. Recalculate benchmark claims from the recorded samples. Keep archived results and release results identifiable in prose and data.
5. In the website checkout, run `bun run check`, `bun run build`, and `bun run check:links`. Inspect the generated search index and agent files.
6. Open the per-page Markdown, `/llms.txt`, and `/llms-full.txt`. Check that links, code samples, and measured values survive without site components.
7. Check localized pages and the release sync. A frozen binary can predate its reviewed guide. Rehearse publication with that binary's revision.
8. Report changed pages, exact checks, and anything that requires a public release or another host.

Update the affected guide and generated reference with each public behavior change. Review examples before carrying them into another release.
Use the [editorial sources](sources.md) when a writing or verification decision needs more detail.
