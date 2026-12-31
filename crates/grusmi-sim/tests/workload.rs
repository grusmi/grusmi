use grusmi_abi::{Dur, Ts};
use grusmi_hal::{Instr, Rng, decode_behavior};
use grusmi_sched::default_registry;
use grusmi_sim::{Behavior, Distribution, Range, Workload, build_kernel, compile, job_specs};

const EXAMPLE: &str = include_str!("../../../workloads/example.toml");
const SMALL: &str = include_str!("../../../workloads/small.toml");

#[test]
fn parses_the_example_workloads() {
    let example = Workload::parse(EXAMPLE).unwrap();
    assert_eq!(example.seed, 42);
    assert_eq!(example.duration, Dur::from_hours(8));
    assert_eq!(example.behaviors["small_fix"].instructions.len(), 4);
    let small = Workload::parse(SMALL).unwrap();
    assert_eq!(small.cores.len(), 2);
}

#[test]
fn ranges_accept_text_numbers_and_reject_inverted_bounds() {
    assert_eq!(Range::parse("200..600"), Ok(Range { lo: 200, hi: 600 }));
    assert_eq!(Range::parse("300"), Ok(Range { lo: 300, hi: 300 }));
    assert!(Range::parse("600..200").is_err());
    assert!(Range::parse("a..b").is_err());
}

#[test]
fn distributions_sample_inside_their_shape() {
    let mut rng = Rng::new(1);
    let fixed = Distribution::Fixed {
        value: Dur::from_secs(1),
    };
    assert_eq!(fixed.sample(&mut rng), Dur::from_secs(1));
    let uniform = Distribution::Uniform {
        min: Dur::from_secs(1),
        max: Dur::from_secs(2),
    };
    let sample = uniform.sample(&mut rng);
    assert!(sample >= Dur::from_secs(1) && sample <= Dur::from_secs(2));
}

#[test]
fn malformed_workloads_report_clear_errors() {
    let cases = [
        (
            SMALL.replace("behavior = \"fix\"", "behavior = \"missing\""),
            "unknown behavior `missing`",
        ),
        (
            SMALL.replace("repeat = \"1..3\"", "repeat = \"3..1\""),
            "lower bound above its upper bound",
        ),
        (
            SMALL.replace(
                "{ exit = true, out = \"50..200\" }",
                "{ exit = true, tool = \"fs.read\", out = \"50..200\" }",
            ),
            "exactly one of",
        ),
        (
            SMALL.replace("tests.run", "tests run"),
            "behavior `fix`: invalid capability: \"tests run\"",
        ),
        (
            SMALL.replace("tool = \"tests.run\"", "tool = \"deploy\""),
            "unknown tool `deploy`",
        ),
        (
            SMALL.replace("seed = 1", "seed = 1\nsurprise = true"),
            "unknown field",
        ),
    ];
    for (source, expected) in cases {
        let error = Workload::parse(&source).err().unwrap_or_default();
        assert!(
            error.contains(expected),
            "expected `{expected}` in `{error}`"
        );
    }
}

#[test]
fn compiled_behaviors_respect_repeats_and_probabilities() {
    let always: Behavior = toml::from_str(
        "instructions = [{ tool = \"fs.read\", out = \"10\", repeat = \"3\", parallel = 2 }, { ask_human = 1.0, out = \"5\" }, { ask_human = 0.0, out = \"5\" }, { exit = true, out = \"7\" }]",
    )
    .unwrap();
    let instrs = compile(&always, &mut Rng::new(1));
    assert_eq!(
        instrs,
        vec![
            Instr::Tool {
                name: "fs.read".to_owned(),
                count: 2,
                out: 10
            },
            Instr::Tool {
                name: "fs.read".to_owned(),
                count: 2,
                out: 10
            },
            Instr::Tool {
                name: "fs.read".to_owned(),
                count: 2,
                out: 10
            },
            Instr::AskHuman { out: 5 },
            Instr::Exit {
                out: 7,
                implicit: false
            },
        ]
    );
}

#[test]
fn jobs_are_deterministic_and_follow_the_rate() {
    let workload = Workload::parse(EXAMPLE).unwrap();
    let first = job_specs(&workload);
    assert_eq!(first.len(), job_specs(&workload).len());
    assert!((80..=160).contains(&first.len()), "{}", first.len());
    assert!(first.windows(2).all(|pair| pair[0].at <= pair[1].at));
    assert!(
        first
            .iter()
            .all(|job_spec| job_spec.at < Ts(workload.duration.0))
    );
    assert!(decode_behavior(&first[0].job_spec.system_prompt).is_some());
    assert_eq!(
        first[0].job_spec.executable.can_text(),
        ["fs.read", "sys_request_human", "tests.run"]
    );
    let small = Workload::parse(SMALL).unwrap();
    assert_eq!(job_specs(&small).len(), 20);
}

#[test]
fn builds_a_kernel_with_the_default_registry() {
    let workload = Workload::parse(SMALL).unwrap();
    assert!(build_kernel(&workload, &default_registry()).is_ok());
    let mut unknown = workload.clone();
    unknown.kernel.swapper.kind = "clairvoyant".to_owned();
    let error = build_kernel(&unknown, &default_registry()).err().unwrap();
    assert!(
        error.contains("unknown swapper policy `clairvoyant`"),
        "{error}"
    );
}

#[test]
fn numbers_that_would_break_the_run_are_rejected() {
    let local = "cache = { kind = \"none\" }";
    let cases = [
        (SMALL.replace("rate_per_hour = 20", "rate_per_hour = nan"), "rate_per_hour"),
        (SMALL.replace("rate_per_hour = 20", "rate_per_hour = inf"), "rate_per_hour"),
        (SMALL.replace("weight = 1.0", "weight = nan"), "weight"),
        (SMALL.replace("median = \"2m\", p90 = \"6m\"", "median = \"2m\", p90 = \"1m\""), "p90 below its median"),
        (SMALL.replace("min = \"200ms\", max = \"2s\"", "min = \"3s\", max = \"2s\""), "min above its max"),
        (SMALL.replace(local, &format!("{local}\nfailure_rate = 1.5")), "failure_rate"),
        (SMALL.replace(local, &format!("{local}\noutages = [{{ start = \"3h\", end = \"2h\" }}]")), "must start before it ends"),
        (
            SMALL.replace(
                local,
                &format!("{local}\noutages = [{{ start = \"1h\", end = \"3h\" }}, {{ start = \"2h\", end = \"4h\" }}]"),
            ),
            "overlap",
        ),
    ];
    for (source, expected) in cases {
        let error = Workload::parse(&source).err().unwrap_or_default();
        assert!(
            error.contains(expected),
            "expected `{expected}` in `{error}`"
        );
    }
}

#[test]
fn misspelled_keys_are_rejected() {
    let cases = [
        SMALL.replace(
            "median = \"2m\", p90",
            "medain = \"2m\", median = \"2m\", p90",
        ),
        SMALL.replace("cached_input = 0.0 }", "cached_input = 0.0, extra = 1 }"),
        SMALL.replace(
            "cache = { kind = \"none\" }",
            "cache = { kind = \"none\", foo = 1 }",
        ),
    ];
    for source in cases {
        let error = Workload::parse(&source).err().unwrap_or_default();
        assert!(
            error.contains("unknown field"),
            "expected `unknown field` in `{error}`"
        );
    }
    let workload = Workload::parse(&SMALL.replace(
        "{ kind = \"threshold\", after = \"10m\" }",
        "{ kind = \"never\", after = \"10m\" }",
    ))
    .unwrap();
    let error = build_kernel(&workload, &default_registry())
        .err()
        .unwrap_or_default();
    assert!(error.contains("unknown parameter `after`"), "{error}");
}

#[test]
fn tools_accept_an_optional_parameter_schema() {
    let with_schema = SMALL.replace(
        "result_tokens = \"100..800\"",
        "result_tokens = \"100..800\"\nparameters = { type = \"object\", required = [\"path\"] }",
    );
    let workload = Workload::parse(&with_schema).unwrap();
    assert_eq!(
        workload.tools["fs.read"].parameters,
        serde_json::json!({ "type": "object", "required": ["path"] })
    );
    let plain = Workload::parse(SMALL).unwrap();
    assert_eq!(
        plain.tools["fs.read"].parameters,
        serde_json::json!({ "type": "object", "properties": {} })
    );
}
