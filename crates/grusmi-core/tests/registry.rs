use grusmi_abi::Pid;
use grusmi_core::{Dispatch, DispatchView, Params, Registry};

struct Fixed(u32);

impl Dispatch for Fixed {
    fn pick(&mut self, view: &DispatchView) -> Option<Pid> {
        view.ready.first().map(|entry| entry.pid)
    }

    fn quantum_turns(&self) -> u32 {
        self.0
    }
}

fn registry() -> Registry {
    let mut registry = Registry::default();
    registry.register_dispatch("fixed", |params| {
        let quantum = params
            .get("quantum")
            .map_or(Ok(1), |value| value.parse::<u32>())
            .map_err(|error| error.to_string())?;
        Ok(Box::new(Fixed(quantum)))
    });
    registry
}

#[test]
fn builds_registered_policies_with_their_params() {
    let params = Params::from([("quantum".to_owned(), "7".to_owned())]);
    let policy = registry().dispatch("fixed", &params).unwrap();
    assert_eq!(policy.quantum_turns(), 7);
}

#[test]
fn unknown_policies_are_errors() {
    let error = registry()
        .dispatch("missing", &Params::new())
        .err()
        .unwrap();
    assert_eq!(error, "unknown dispatch policy `missing`");
    let error = registry().placement("fixed", &Params::new()).err().unwrap();
    assert_eq!(error, "unknown placement policy `fixed`");
}

#[test]
fn constructor_errors_propagate() {
    let params = Params::from([("quantum".to_owned(), "many".to_owned())]);
    assert!(registry().dispatch("fixed", &params).is_err());
}
