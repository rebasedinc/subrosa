# sr ci verify

Run `sr --format json ci verify PLAN RECORD...` with the release that produced the original [plan](ci.md) or [test bundle](test.md).

1. Give one complete record per assigned shard. Match `shard.plan` to `ci-plan.digest`.
   Require `shard-end` and exactly one `item-end` per assignment with status `ran` or `reused`. Unit results need result keys.
2. For bundles, `--native` requires each shard host to match its target. An ordinary plan gives `SR0005` with this flag.
   Repeat `--base RECORD` for base revision comparisons. Matching failures still fail.
3. Require exit 0, one `coverage` record, empty `missing` and `verified = assignments`.
   `missing` lists required checks that the plan does not cover, such as `test in PACKAGE: CONTEXT`.
   An absent shard record does not appear there.
   Match `rows` by `item` and `shard`. Require `status=verified` for every assignment. Keep `results` and nullable `base`.
4. On `SR5041`, inspect each row with `status` `missing`, `failed` or `cancelled`. Remove duplicate records.
   If `missing` names a check, correct the policy or the inputs and replan.
   Rerun incomplete shards against the same plan. Replace their records and verify the full set again.

Replan after any source change. Never combine records from different plans.
If required checks lack assignments, fix the inputs and replan.

Coverage applies only to planned work. Check excluded tests and job exits separately.
