//! Bit-for-bit PBM snapshot tests against `tests/fixtures/*.pbm`.
//! Run with `UPDATE_SNAPSHOTS=1 cargo test --test pbm_snapshots` to generate `.pbm.new`
//! candidates for human visual inspection before accepting them as `.pbm` fixtures.

use std::fs;
use std::path::PathBuf;

use time::macros::datetime;

use epaper_status::frame::Frame;
use epaper_status::screens::offline_update::{self, FailureEntry, ReportSummary, ServiceState};
use epaper_status::screens::remote_upload::{
    self,
    hook::{default_log_dirs, HookRecord, HookStatus, UploadHookSpec},
    roster::Roster,
    ConnState, OnlineState,
};
use epaper_status::vehicle::{SerialNumber, Vincode};

fn sample_sn(n: u8) -> SerialNumber {
    SerialNumber::parse(&format!("FTF62A178821B26AR00018A{n:02}")).expect("sample sn must be valid")
}

fn sample_vin(n: u8) -> Vincode {
    Vincode::parse(&format!("RJ021ME35VS0013{n:02}")).expect("sample vin must be valid")
}

fn assert_pbm_snapshot(name: &str, frame: &Frame) {
    let fixtures_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let expected_path = fixtures_dir.join(format!("{name}.pbm"));
    let actual = frame.to_pbm();

    if std::env::var("UPDATE_SNAPSHOTS").as_deref() == Ok("1") {
        fs::create_dir_all(&fixtures_dir).expect("fixtures dir must create");
        let candidate_path = fixtures_dir.join(format!("{name}.pbm.new"));
        fs::write(&candidate_path, &actual).expect("candidate pbm must write");
        return;
    }

    let expected = fs::read(&expected_path).unwrap_or_else(|e| {
        panic!(
            "missing fixture {}: {e} (run UPDATE_SNAPSHOTS=1 cargo test --test pbm_snapshots and inspect .pbm.new first)",
            expected_path.display()
        )
    });
    assert_eq!(
        actual, expected,
        "PBM snapshot mismatch for {name}; run UPDATE_SNAPSHOTS=1 to inspect diff"
    );
}

#[test]
fn offline_update_normal_snapshot() {
    let model = offline_update::Model {
        service: ServiceState::Active,
        link_up: true,
        arp_reachable: true,
        report: Some(ReportSummary {
            failed: 2,
            total: 3,
            avg_secs: Some(95),
            recent_failures: vec![
                FailureEntry {
                    run_index: 3,
                    reason: "ECU flash write failed at block 214".to_owned(),
                },
                FailureEntry {
                    run_index: 2,
                    reason: "ECU rejected the flashed image at boot check, rolled back".to_owned(),
                },
            ],
        }),
    };
    assert_pbm_snapshot("offline_update_normal", &offline_update::view(&model));
}

#[test]
fn offline_update_no_report_snapshot() {
    let model = offline_update::Model::default();
    assert_pbm_snapshot("offline_update_no_report", &offline_update::view(&model));
}

#[test]
fn remote_upload_fourteen_snapshot() {
    let vehicles: Vec<SerialNumber> = (1..=14).map(sample_sn).collect();
    let since = datetime!(2026-12-19 00:00:00 UTC);
    let until = datetime!(2026-12-19 06:00:00 UTC);
    let dirs = default_log_dirs();

    let hook_specs: Vec<UploadHookSpec> = [1u8, 2, 4, 6, 9]
        .into_iter()
        .map(|n| UploadHookSpec {
            sn: sample_sn(n),
            vin: sample_vin(n),
            since,
            until,
            dirs: dirs.clone(),
        })
        .collect();

    let mut roster = Roster::default();
    let statuses = [
        (1u8, HookStatus::Pending),
        (2, HookStatus::Failed),
        (4, HookStatus::Waiting),
        (6, HookStatus::Accepted),
        (9, HookStatus::Completed),
    ];
    for (n, status) in statuses {
        let sn = sample_sn(n);
        roster.hooks.push(HookRecord {
            sn,
            request_id: format!("req-{n:02}"),
            sent_at: since,
            last_progress_at: None,
            since,
            until,
            dirs: dirs.clone(),
            status,
            reason: String::new(),
        });
    }

    let mut model = remote_upload::Model::new(vehicles, &hook_specs, &roster);
    model.conn = ConnState::Active;
    for (n, online) in [
        (1u8, OnlineState::Unknown),
        (2, OnlineState::Online),
        (3, OnlineState::Online),
        (4, OnlineState::Offline),
        (5, OnlineState::Offline),
        (6, OnlineState::Online),
        (7, OnlineState::Online),
        (8, OnlineState::Online),
        (9, OnlineState::Online),
        (10, OnlineState::Online),
    ] {
        if let Some(v) = model.vehicles.get_mut(&sample_sn(n)) {
            v.online = online;
        }
    }

    assert_pbm_snapshot("remote_upload_fourteen", &remote_upload::view(&model));
}

#[test]
fn remote_upload_monitor_only_snapshot() {
    let sn1 = sample_sn(1);
    let sn2 = sample_sn(2);
    let mut model = remote_upload::Model::new(vec![sn1, sn2], &[], &Roster::default());
    model.conn = ConnState::Active;
    model
        .vehicles
        .get_mut(&sn1)
        .expect("vehicle 1 must exist")
        .online = OnlineState::Online;
    model
        .vehicles
        .get_mut(&sn2)
        .expect("vehicle 2 must exist")
        .online = OnlineState::Offline;

    assert_pbm_snapshot("remote_upload_monitor_only", &remote_upload::view(&model));
}

#[test]
fn remote_upload_auth_err_snapshot() {
    let vehicles = vec![sample_sn(1), sample_sn(2)];
    let mut model = remote_upload::Model::new(vehicles, &[], &Roster::default());
    model.conn = ConnState::AuthError;

    assert_pbm_snapshot("remote_upload_auth_err", &remote_upload::view(&model));
}
