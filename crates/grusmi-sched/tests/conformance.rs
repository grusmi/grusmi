use grusmi_abi::{JobId, Pid};
use grusmi_core::{Admission, AdmissionView, Dispatch, DispatchView, Params};
use grusmi_sched::{conformance, default_registry};

#[test]
fn every_registered_policy_passes_its_conformance_suite() {
    let registry = default_registry();
    let none = Params::new();
    let threshold = Params::from([("after".to_owned(), "5m".to_owned())]);
    conformance::admission(&|| registry.admission("fifo", &none).unwrap()).unwrap();
    conformance::swapper(&|| registry.swapper("never", &none).unwrap()).unwrap();
    conformance::swapper(&|| registry.swapper("threshold", &threshold).unwrap()).unwrap();
    conformance::domain_select(&|| registry.domain_select("cheapest", &none).unwrap()).unwrap();
    conformance::dispatch(&|| registry.dispatch("fifo", &none).unwrap()).unwrap();
    conformance::dispatch(&|| registry.dispatch("round_robin", &none).unwrap()).unwrap();
    conformance::placement(&|| registry.placement("cheapest", &none).unwrap()).unwrap();
}

struct Greedy;

impl Admission for Greedy {
    fn admit(&mut self, view: &AdmissionView) -> Vec<JobId> {
        view.queue.iter().map(|queued| queued.job).collect()
    }
}

struct Favourite;

impl Dispatch for Favourite {
    fn pick(&mut self, view: &DispatchView) -> Option<Pid> {
        view.ready.iter().map(|entry| entry.pid).min()
    }

    fn quantum_turns(&self) -> u32 {
        1
    }
}

#[test]
fn the_suite_rejects_policies_that_break_the_contract() {
    let greedy = conformance::admission(&|| Box::new(Greedy)).unwrap_err();
    assert!(greedy.contains("more jobs than free slots"), "{greedy}");
    let favourite = conformance::dispatch(&|| Box::new(Favourite)).unwrap_err();
    assert!(favourite.contains("starved"), "{favourite}");
}
