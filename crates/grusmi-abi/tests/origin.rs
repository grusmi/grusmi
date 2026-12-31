use grusmi_abi::exe::Share;
use grusmi_abi::flows::{Mark, Sink, Source, Taint, unshared};
use grusmi_abi::{Confidentiality, Note, Schema, Trust};

use Confidentiality::{Confidential, Public};
use Trust::{Trusted, Untrusted};

fn mark(confidentiality: Confidentiality, trust: Trust) -> Mark {
    Mark {
        confidentiality,
        trust,
        implied: false,
    }
}

fn folder(node: &str, path: &str) -> Source {
    Source::Path {
        node: node.to_owned(),
        path: path.to_owned(),
    }
}

fn of(marks: &[(Source, Mark)]) -> Taint {
    let mut taint = Taint::default();
    for (source, mark) in marks {
        taint.add(source.clone(), *mark);
    }
    taint
}

#[test]
fn one_untrusted_part_makes_the_whole_untrusted() {
    assert_eq!(Trusted.join(Trusted), Trusted);
    assert_eq!(Trusted.join(Untrusted), Untrusted);
    assert_eq!(Untrusted.join(Trusted), Untrusted);
    assert_eq!(Trust::default(), Untrusted);
    assert_eq!(serde_json::to_string(&Untrusted).unwrap(), "\"untrusted\"");
}

#[test]
fn a_value_has_the_highest_level_and_the_lowest_trust_of_its_sources() {
    let nothing = Taint::default();
    assert_eq!(
        (nothing.confidentiality(), nothing.trust()),
        (Public, Trusted)
    );
    let mixed = of(&[
        (Source::Operator, mark(Confidential, Trusted)),
        (Source::Input("city".to_owned()), mark(Public, Untrusted)),
    ]);
    assert_eq!(mixed.confidentiality(), Confidential);
    assert_eq!(mixed.trust(), Untrusted);
    assert_eq!(mixed.secrets().collect::<Vec<_>>(), [&Source::Operator]);
}

#[test]
fn what_only_decided_the_path_is_as_secret_as_what_was_read_but_for_the_core() {
    let secret = of(&[(Source::Operator, mark(Confidential, Untrusted))]);
    let decided = secret.clone().implied();
    assert_eq!(decided.confidentiality(), Confidential);
    assert_eq!(decided.read_confidentiality(), Public);
    assert_eq!(secret.read_confidentiality(), Confidential);
    assert_eq!(decided.secrets().count(), 1);
    assert_eq!(decided.clone().with(&secret), secret);
    assert_eq!(secret.clone().with(&decided), secret);
}

#[test]
fn a_node_that_becomes_confidential_raises_only_what_came_from_it() {
    let sources = [
        folder("docs", "reports/"),
        Source::Host {
            node: "web".to_owned(),
            host: "example.com".to_owned(),
        },
        Source::Node("mail".to_owned()),
        Source::Input("docs".to_owned()),
        Source::Model,
    ];
    let open: Vec<_> = sources
        .iter()
        .map(|source| (source.clone(), mark(Public, Untrusted)))
        .collect();
    for (node, raised) in [("docs", 0), ("web", 1), ("mail", 2)] {
        let mut taint = of(&open);
        taint.seal(node);
        assert_eq!(taint.secrets().collect::<Vec<_>>(), [&sources[raised]]);
    }
    let mut taint = of(&open);
    taint.seal("other");
    assert_eq!(taint, of(&open));
}

#[test]
fn a_closed_type_gives_trust_and_keeps_the_level() {
    let secret = of(&[(Source::Model, mark(Confidential, Untrusted))]);
    let closed = secret.clone().through(Some(&Schema::YesNo));
    assert_eq!(
        (closed.confidentiality(), closed.trust()),
        (Confidential, Trusted)
    );
    assert_eq!(secret.clone().through(Some(&Schema::Text)), secret);
}

#[test]
fn a_note_keeps_its_sources_when_it_is_written_down() {
    let origins = of(&[
        (folder("docs", "reports/"), mark(Confidential, Untrusted)),
        (Source::Unknown, mark(Public, Trusted)),
    ])
    .with(&of(&[(Source::Operator, mark(Confidential, Trusted))]).implied());
    let note = Note {
        id: "1-0".to_owned(),
        text: "x".to_owned(),
        confidentiality: Confidential,
        origins,
        replaces: None,
    };
    let text = serde_json::to_string(&note).unwrap();
    assert_eq!(serde_json::from_str::<Note>(&text).unwrap(), note);
    let old: Note = serde_json::from_str(r#"{"id":"1-0","text":"old"}"#).unwrap();
    assert_eq!(old.origins, Taint::default());
}

#[test]
fn a_secret_needs_a_share_for_every_place_it_goes_to() {
    let share = |destination: &str| Share {
        line: 1,
        source: "reports/".to_owned(),
        source_node: Some("docs".to_owned()),
        destination: destination.to_owned(),
        destination_node: destination.contains('@').then(|| "mail".to_owned()),
    };
    let reports = folder("docs", "reports/a.txt");
    let taint = of(&[
        (reports.clone(), mark(Confidential, Untrusted)),
        (Source::Model, mark(Public, Untrusted)),
    ]);
    let ana = Sink::Address {
        node: "mail".to_owned(),
        address: "ana@example.com".to_owned(),
    };
    let site = Sink::Host("example.com".to_owned());
    let both = [ana.clone(), site];
    let shares = [share("ana@example.com"), share("example.com")];
    assert_eq!(unshared(&taint, &shares[..1], &both), [&reports]);
    assert_eq!(unshared(&taint, &shares[1..], &both), [&reports]);
    assert!(unshared(&taint, &shares, &both).is_empty());
    assert!(unshared(&taint, &shares[..1], &[ana]).is_empty());
    let unknown = of(&[(Source::Unknown, mark(Confidential, Untrusted))]);
    let named = Share {
        source: Source::Unknown.to_string(),
        source_node: None,
        ..share("example.com")
    };
    assert_eq!(unshared(&unknown, &[named], &both[1..]).len(), 1);
}

#[test]
fn a_share_covers_only_the_node_it_keeps() {
    let team = |node: &str| Sink::Address {
        node: node.to_owned(),
        address: "team".to_owned(),
    };
    let share = |source: Option<&str>, destination: Option<&str>| Share {
        line: 1,
        source: "reports/".to_owned(),
        source_node: source.map(str::to_owned),
        destination: "team".to_owned(),
        destination_node: destination.map(str::to_owned),
    };
    let covers = |share: &Share, from: &str, to: &str| {
        share.covers(&folder(from, "reports/a.txt"), &team(to))
    };
    let chosen = share(Some("docs"), Some("mail"));
    assert!(covers(&chosen, "docs", "mail"));
    assert!(!covers(&chosen, "vault", "mail"));
    assert!(!covers(&chosen, "docs", "social"));
    for open in [
        share(None, Some("mail")),
        share(Some("docs"), None),
        share(None, None),
    ] {
        assert!(!covers(&open, "docs", "mail"), "{open}");
    }
    assert_eq!(
        chosen.to_string(),
        "Share reports/ in docs with team in mail"
    );
}

#[test]
fn what_came_from_a_node_follows_it_to_its_new_name_and_never_loses_its_level() {
    let site = Source::Host {
        node: "web".to_owned(),
        host: "example.com".to_owned(),
    };
    let taint = of(&[
        (folder("docs", "a.txt"), mark(Public, Trusted)),
        (folder("vault", "a.txt"), mark(Confidential, Untrusted)),
        (Source::Node("mail".to_owned()), mark(Public, Trusted)),
        (Source::Operator, mark(Public, Trusted)),
        (site, mark(Public, Untrusted)),
    ]);
    assert_eq!(
        taint.nodes().into_iter().collect::<Vec<_>>(),
        ["docs", "mail", "vault", "web"]
    );

    let renamed = taint.renamed(|node| match node {
        "docs" | "vault" => Some("shelf".to_owned()),
        "web" => Some("pages".to_owned()),
        _ => None,
    });

    let site = Source::Host {
        node: "pages".to_owned(),
        host: "example.com".to_owned(),
    };
    assert_eq!(
        renamed,
        of(&[
            (folder("shelf", "a.txt"), mark(Confidential, Untrusted)),
            (site, mark(Public, Untrusted)),
            (Source::Unknown, mark(Confidential, Untrusted)),
            (Source::Operator, mark(Public, Trusted)),
        ])
    );
}
