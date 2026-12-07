use std::{
    future::Future,
    pin::pin,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};

use super::{Asked, Candidate, Names, Source, VersionReq, Versions};
use crate::{
    diagnostic::Diagnostic,
    model::Joining,
    resolve::Index,
    source::{Answer, Ask, Asking, Class, Key},
    sys::rt::{self, Asker, Receiver, Sender},
};

use crate::graph;

/// Contract: metadata without a written feature hint guesses required edges only.
/// A weak feature can make the solver read an inactive package. Its defaults must not start another branch.
/// Catches a metadata read that enables the default feature.
/// Oracle: the literal required edge below. The optional gamma edge belongs to the unrequested default.
#[test]
fn an_unknown_feature_hint_guesses_only_required_edges() {
    let names = Names::new(&graph());
    let line = format!(
        r#"{{"name":"alpha","vers":"1.0.0","deps":[{{"name":"beta","req":"^1","features":["one"],"optional":false,"default_features":false,"target":null,"kind":"normal"}},{{"name":"gamma","req":"^1","features":[],"optional":true,"default_features":false,"target":null,"kind":"normal"}}],"cksum":"{}","features":{{"default":["dep:gamma"]}},"yanked":false}}"#,
        "0".repeat(64)
    );
    let candidate = Candidate::read(&Joining::new(&names), "crates-io", line.as_bytes())
        .unwrap()
        .unwrap();
    let record = Versions::new(vec![candidate]);
    let got: Vec<_> = record
        .likely(&[], &Asked::default(), &names)
        .unwrap()
        .into_iter()
        .map(|((source, name, requirement, features, default), added)| {
            let names = names.read();
            (
                source.clone(),
                names.text(name).to_owned(),
                requirement.unwrap().to_string(),
                features
                    .iter()
                    .map(|&feature| names.text(feature).to_owned())
                    .collect::<Vec<_>>(),
                default,
                added
                    .iter()
                    .map(|&feature| names.text(feature).to_owned())
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![(
            Source::Registry("crates-io".into()),
            "beta".to_owned(),
            "^1".to_owned(),
            vec!["one".to_owned()],
            false,
            Vec::<String>::new(),
        )]
    );
}

/// Contract: the bridge sends a new feature, a newly enabled default, or a sooner class once.
/// The first requirement stays. A frozen answer permits new features and needs no second wait.
/// Catches duplicate asks, a lost promotion, a replaced requirement, and defaults that shrink or never grow.
/// Oracle: the literal question stream below. The deadline guards a stopped worker.
#[test]
fn the_bridge_sends_only_new_features_defaults_and_priorities() {
    let names = Arc::new(Names::new(&graph()));
    let (alpha, beta, one, two, three) = {
        let mut names = names.write();
        (
            names.intern_str("alpha").unwrap(),
            names.intern_str("beta").unwrap(),
            names.intern_str("one").unwrap(),
            names.intern_str("two").unwrap(),
            names.intern_str("three").unwrap(),
        )
    };
    let versions = |name: &str, version: &str| {
        let line = format!(
            r#"{{"name":"{name}","vers":"{version}","deps":[],"cksum":"{}","features":{{}},"yanked":false}}"#,
            "0".repeat(64)
        );
        Arc::new(Versions::new(vec![
            Candidate::read(&Joining::new(&names), "crates-io", line.as_bytes())
                .unwrap()
                .unwrap(),
        ]))
    };
    let (a, b) = (versions("alpha", "1.0.0"), versions("beta", "2.0.0"));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&observed);
    let work = move |asker: &mut Asker<Ask, (Key, Answer)>| -> Result<[String; 3], Diagnostic> {
        let source = Source::Registry("crates-io".into());
        let (first, other) = (VersionReq::parse("^1").unwrap(), VersionReq::parse("^2").unwrap());
        let mut index = Asking::new(asker);
        for (version, features, default) in [
            (&first, &[one][..], false),
            (&first, &[one][..], false),
            (&other, &[one][..], false),
            (&other, &[two][..], false),
            (&other, &[two][..], true),
        ] {
            index.want((&source, alpha, Some(version), features, default));
        }
        // This request separates the first default hint from its duplicate.
        index.want((&source, beta, Some(&other), &[two], false));
        index.want((&source, alpha, Some(&other), &[two], true));
        index.want((&source, alpha, Some(&first), &[one], false));
        let first = index.versions(&source, alpha)?;
        for _ in 0..2 {
            index.want((&source, alpha, Some(&other), &[three], false));
        }
        let cached = index.versions(&source, alpha)?;
        let next = index.versions(&source, beta)?;
        Ok([first, cached, next].map(|versions| {
            versions
                .candidates()
                .iter()
                .map(|version| version.version.to_string())
                .collect::<Vec<_>>()
                .join(",")
        }))
    };
    let serve = async move |mut asks: Receiver<Ask>, answers: Sender<(Key, Answer)>| {
        let mut deadline = pin!(rt::sleep(Duration::from_secs(20)));
        let mut answered = Vec::new();
        loop {
            let next = std::future::poll_fn(|context| {
                if let Poll::Ready(next) = asks.poll_next(context) {
                    return Poll::Ready(next);
                }
                deadline.as_mut().poll(context).map(|()| None)
            })
            .await;
            let Some((key, class, asked)) = next else {
                return;
            };
            let row = {
                let names = names.read();
                let name = names.text(key.1);
                match asked {
                    None => format!("{name} {class:?}"),
                    Some(asked) => {
                        let requirement = asked.requirement.map_or_else(|| "-".to_owned(), |v| v.to_string());
                        let features = asked
                            .features
                            .iter()
                            .map(|&feature| names.text(feature))
                            .collect::<Vec<_>>()
                            .join(",");
                        format!("{name} {class:?} {requirement} {features} {}", asked.default)
                    }
                }
            };
            seen.lock().unwrap().push(row);
            if !answered.contains(&key) && (key.1 == alpha || class == Class::Wait) {
                let answer = if key.1 == alpha {
                    Arc::clone(&a)
                } else {
                    assert_eq!(key.1, beta);
                    Arc::clone(&b)
                };
                answered.push(key.clone());
                answers.send((key, Ok(answer)));
            }
        }
    };
    let outcome = rt::Runtime::new()
        .unwrap()
        .run(async |context| context.ask(work, serve).await);
    assert_eq!(outcome, Ok(["1.0.0", "1.0.0", "2.0.0"].map(str::to_owned)));
    assert_eq!(
        *observed.lock().unwrap(),
        [
            "alpha Soon ^1 one false",
            "alpha Soon ^2 two false",
            "alpha Soon ^2 two true",
            "beta Soon ^2 two false",
            "alpha Wait",
            "alpha Soon ^2 three false",
            "beta Wait",
        ]
        .map(str::to_owned)
    );
}
