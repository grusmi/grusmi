use std::sync::Arc;

use grusmi_abi::{CacheKind, CoreId, CoreSpec, Cost, CpuRequest, Feature, Message};
use grusmi_hal::{CoreDriver, FakeCpu, FakeProfile, Instr, encode_behavior, fold};

fn spec() -> CoreSpec {
    CoreSpec {
        id: CoreId::new("fake-1"),
        family: "fake".to_owned(),
        features: vec![Feature::new("tools")],
        context_window: 128_000,
        max_output_tokens: None,
        cost: Cost {
            input: 1.0,
            output: 2.0,
            cached_input: 0.1,
            cache_write: None,
        },
        concurrency: 1,
        tokens_per_minute: None,
        speed_tps: 50.0,
        cache: CacheKind::None,
        size: grusmi_abi::CoreSize::Small,
        max_confidentiality: grusmi_abi::Confidentiality::Confidential,
    }
}

fn request() -> CpuRequest {
    CpuRequest {
        messages: vec![
            Message::system(encode_behavior(&[Instr::Exit {
                out: 10,
                implicit: true,
            }])),
            Message::user("job 0"),
        ],
        tools: Vec::new(),
        max_tokens: None,
        temperature: None,
        seed: None,
        cache_hints: Vec::new(),
        output: None,
    }
}

#[test]
fn any_core_driver_can_live_behind_a_trait_object() {
    let direct = FakeCpu::new(spec(), FakeProfile::default(), 4);
    let expected = pollster::block_on(fold(direct.generate(request()))).unwrap();
    let boxed: Arc<dyn CoreDriver> = Arc::new(FakeCpu::new(spec(), FakeProfile::default(), 4));
    assert_eq!(
        pollster::block_on(fold(boxed.generate(request()))).unwrap(),
        expected
    );
    assert!(pollster::block_on(boxed.probe()));
    assert_eq!(boxed.describe().driver, "fake");
}
