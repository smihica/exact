//! Rejected data activation must not be mistaken for a settled first frame.
use super::*;

/// A data module that does not load (a TypeScript module whose top level
/// throws) fails `clock data`, and so a test's first step, with its own
/// error, rather than settling as if its data had landed.
#[test]
fn clock_data_answers_a_module_that_did_not_load() {
    #[derive(Default)]
    struct Unloadable;
    impl DataSource for Unloadable {
        fn ready(&self) -> bool {
            false
        }
        fn activate(&mut self) -> Result<(), DataError> {
            Err(DataError::Unavailable(
                "exact-js: the module did not load: Property 'Intl' doesn't exist".into(),
            ))
        }
        fn query(&mut self, source: &str, _: &[Value]) -> Result<Value, DataError> {
            Err(DataError::UnknownSource(source.into()))
        }
    }
    struct NeverMade;
    impl Default for NeverMade {
        fn default() -> Self {
            panic!("a rejected module must not construct hatches")
        }
    }
    impl crate::hatches::Hatches for NeverMade {}
    let plan =
        contract::compile("component App\n  view\n    text \"hi\" testId=\"log\" height=20\n")
            .unwrap();
    for displayed in [false, true] {
        let (mut p, _) = Presenter::boot_with(
            &plan.encode(),
            Unloadable,
            (300.0, 300.0),
            1.0,
            std::path::PathBuf::new(),
            PainterChoice::Cpu,
        )
        .unwrap();
        if displayed {
            p.set_hatches(Some(crate::hatches::install::<NeverMade>(&[])));
            let frame = p.display_frame().unwrap();
            assert!(p.display_complete(&frame));
            assert_eq!(p.data_state(), -1);
        }
        let reply: serde_json::Value =
            serde_json::from_str(&handle(&mut p, r#"{"op":"clock","data":true}"#)).unwrap();
        let error = reply["error"].as_str().unwrap_or_default();
        assert!(
            error.starts_with("clock data: activate data: Unavailable")
                && error.contains("Property 'Intl' doesn't exist"),
            "{reply}"
        );
        let logs = handle(&mut p, r#"{"op":"logs"}"#);
        assert!(logs.contains("Property 'Intl' doesn't exist"), "{logs}");
    }
}
