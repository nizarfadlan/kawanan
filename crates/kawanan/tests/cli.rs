//! Parse assertions for the CLI declaration (usage-rs) and the pure-local commands.
use kawanan::cli::{Cli, Commands};
use usage_rs::test::{self as harness, Outcome};

fn parse(args: &[&str]) -> Result<Cli, String> {
    let words = harness::argv(args.iter().copied());
    harness::parse(Cli::spec(), &words.words(), Cli::parse_from)
}

#[test]
fn trade_requires_an_account() {
    let err = parse(&["trade", "abc123"])
        .err()
        .expect("--account is required");
    assert!(err.contains("account"), "{err}");
}

#[test]
fn trade_previews_unless_submit_is_given() {
    let id = "00000000-0000-0000-0000-000000000001";
    let Commands::Trade(t) = parse(&["trade", "abc123", "--account", id])
        .unwrap()
        .command
    else {
        panic!("not trade")
    };
    assert!(!t.submit);
    let Commands::Trade(t) = parse(&["trade", "abc123", "--account", id, "--submit"])
        .unwrap()
        .command
    else {
        panic!("not trade")
    };
    assert!(t.submit);
}

#[test]
fn demo_defaults_and_global_flags() {
    let cli = parse(&["demo"]).unwrap();
    let Commands::Demo(d) = &cli.command else {
        panic!("not demo")
    };
    assert_eq!((d.generations, d.seed), (4, 7));
    assert!(cli.config.is_none());
    let cli = parse(&[
        "demo",
        "--generations",
        "2",
        "-c",
        "x.yaml",
        "--user",
        "a@b.c",
    ])
    .unwrap();
    assert_eq!(
        (cli.config.unwrap().to_str().unwrap(), cli.user.as_deref()),
        ("x.yaml", Some("a@b.c"))
    );
}

#[test]
fn unknown_command_fails_with_usage_error() {
    let words = harness::argv(["paper"]);
    assert!(matches!(
        harness::outcome(Cli::spec(), &words.words(), Cli::parse_from),
        Outcome::Failed(_)
    ));
}
