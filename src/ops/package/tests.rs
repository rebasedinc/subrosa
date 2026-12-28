use super::copied;

/// Contract: the scratch root takes `channel` of the root `[toolchain]`, `[registries]` whole, and `[policy]` without the
/// keys that hold for a package alone, in each form of TOML: a header with a comment, a dotted key, and an array of
/// tables. Each value keeps its text. Catches a reader of lines, which drops the values under a header with a comment
/// and the values of a dotted key, and the feature sets of a root package, which the scratch package cannot name
/// (SR1013). Oracle: the TOML of each table, written by hand.
#[test]
fn the_scratch_root_takes_the_tables_of_the_root_in_each_form() {
    let root = concat!(
        "policy.min-publish-age = \"3 days\"\npolicy.features = [\"left\", \"right\"]\n",
        "policy.test-features = [\"left\"]\npolicy.targets = { \"*\" = [] }\n\n[workspace]\nmembers = [\"app\"]\n\n",
        "[toolchain] # the pin\nchannel = \"1.90.0\"\ntargets = [\"x86_64-unknown-linux-gnu\"]\n\n",
        "[registries] # each index\ncorp = { index = \"sparse+https://corp.test/index/\" }\n\n",
        "[[policy.allow.duplicates]]\npackage = \"alpha\"\nbuckets = [\"1\", \"2\"] # each bucket\nreason = \"two lines\"\n",
    );
    assert_eq!(
        copied(root),
        concat!(
            "\n[toolchain]\nchannel = \"1.90.0\"\n",
            "\n[registries]\ncorp = { index = \"sparse+https://corp.test/index/\" }\n",
            "\n[policy]\nmin-publish-age = \"3 days\"\n",
            "\n[policy.allow]\n",
            "\n[[policy.allow.duplicates]]\npackage = \"alpha\"\nbuckets = [\"1\", \"2\"]\nreason = \"two lines\"\n",
        )
    );
}
