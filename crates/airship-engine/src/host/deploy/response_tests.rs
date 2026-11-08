use super::*;
use airship_protocol::{
    ipc::{Endpoint, HostHome},
    public::Envelope,
};
use serde_json::json;

struct Response(Vec<u8>);
impl Runner for Response {
    fn run(&self, _: &SshRoute, command: &str, input: &[u8]) -> Result<Vec<u8>, ErrorRecord> {
        assert!(!command.contains("StrictHostKeyChecking=no"));
        if command.contains("init --host-mode") {
            let payload: Bootstrap =
                serde_json::from_slice(input).map_err(|_| error("internal", "fixture payload"))?;
            assert_eq!(payload.schema, "airship/bootstrap/v1");
        }
        Ok(self.0.clone())
    }
}
fn route() -> SshRoute {
    SshRoute {
        executable: "/fixture/ssh".into(),
        alias: "box-b".into(),
        options: Vec::new(),
        binary: String::new(),
    }
}

#[test]
fn native_version_probe_checks_the_real_report_before_enrollment() -> Result<(), ErrorRecord> {
    let target = Target {
        platform: Platform::LinuxIntel,
        home: "/fixture/worker".into(),
    };
    let mut data = json!({"version":airship_protocol::VERSION,"python":null,"zipapp":false});
    let response = |data| {
        Response(
            serde_json::to_vec(&Envelope::success("version", "box-b", data)).unwrap_or_default(),
        )
    };
    assert_eq!(
        version(&response(data.clone()), &route(), &target)?,
        airship_protocol::VERSION
    );
    data["version"] = json!("0.0.0");
    assert_eq!(
        version(&response(data.clone()), &route(), &target)
            .err()
            .map(|e| e.code),
        Some("version_skew".into())
    );
    data["version"] = json!(airship_protocol::VERSION);
    data["zipapp"] = json!(true);
    assert!(version(&response(data), &route(), &target).is_err());
    Ok(())
}

#[test]
fn native_upgrade_version_accepts_release_changes_and_refuses_schema_changes()
-> Result<(), ErrorRecord> {
    let mut report = Envelope::success(
        "version",
        "box-b",
        json!({"version":"9.1.0","python":null,"zipapp":false}),
    );
    let encode = |report: &Envelope| {
        serde_json::to_vec(report).map_err(|_| error("internal", "fixture encoding"))
    };
    assert_eq!(native_version_response(&encode(&report)?)?, "9.1.0");
    report.schema = "airship/v2".into();
    assert_eq!(
        native_version_response(&encode(&report)?)
            .err()
            .map(|e| e.code),
        Some("version_skew".into())
    );
    report.schema = airship_protocol::SCHEMA.into();
    report.data["python"] = json!("3");
    assert!(native_version_response(&encode(&report)?).is_err());
    Ok(())
}

#[test]
fn bootstrap_response_must_bind_the_exact_target_home() -> Result<(), ErrorRecord> {
    let source = crate::config::document::Document {
        raw: json!({"self":"box-a","hosts":{"box-a":{},"box-b":{}}}),
        path: "/fixture/source.json".into(),
        controller: true,
        warnings: Vec::new(),
    };
    let mut document = source.host_document("box-b", 1, "fixture", Path::new("/fixture/worker"))?;
    document["publication"] = json!({"generation":"generation-a","revision":1});
    let payload = Bootstrap {
        schema: "airship/bootstrap/v1".into(),
        home: "/fixture/worker".into(),
        document,
        controller: crate::transport::Enrollment {
            endpoint: Endpoint {
                identity: HostHome {
                    host: "box-a".into(),
                    home: "/fixture/controller".into(),
                },
                generation: "generation-a".into(),
            },
            certificate: vec![1],
        },
        peers: Vec::new(),
    };
    let peer = crate::transport::Enrollment {
        endpoint: Endpoint {
            identity: HostHome {
                host: "box-b".into(),
                home: "/fixture/wrong".into(),
            },
            generation: "generation-b".into(),
        },
        certificate: vec![2],
    };
    let output = serde_json::to_vec(&Envelope::success(
        "init",
        "box-b",
        json!({"enrollment":peer}),
    ))
    .map_err(|_| error("internal", "fixture response"))?;
    let failure = bootstrap(
        &Response(output),
        &route(),
        &Target {
            platform: Platform::LinuxIntel,
            home: payload.home.clone(),
        },
        &payload,
    )
    .err()
    .ok_or_else(|| error("internal", "unexpected bootstrap success"))?;
    assert_eq!(failure.code, "delegation_invalid");
    Ok(())
}
