//! Vehicle state types and model for `remote-upload`.

use std::collections::BTreeMap;

use crate::screens::remote_upload::hook::{HookRecord, UploadHookSpec};
use crate::screens::remote_upload::roster::Roster;
use crate::vehicle::SerialNumber;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    Connecting,
    Active,
    AuthError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnlineState {
    Unknown,
    Online,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleState {
    pub sn: SerialNumber,
    pub online: OnlineState,
    pub authorized_hook: Option<UploadHookSpec>,
    pub upload: Option<HookRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub conn: ConnState,
    pub vehicle_order: Vec<SerialNumber>,
    pub vehicles: BTreeMap<SerialNumber, VehicleState>,
}

impl Model {
    pub fn new(
        vehicle_order: Vec<SerialNumber>,
        hooks: &[UploadHookSpec],
        roster: &Roster,
    ) -> Self {
        let hook_by_sn: BTreeMap<SerialNumber, UploadHookSpec> =
            hooks.iter().map(|s| (s.sn, s.clone())).collect();
        let vehicles = vehicle_order
            .iter()
            .map(|&sn| {
                let authorized_hook = hook_by_sn.get(&sn).cloned();
                let upload = authorized_hook
                    .as_ref()
                    .and_then(|spec| roster.find_hook(spec).cloned());
                (
                    sn,
                    VehicleState {
                        sn,
                        online: OnlineState::Unknown,
                        authorized_hook,
                        upload,
                    },
                )
            })
            .collect();
        Self {
            conn: ConnState::Connecting,
            vehicle_order,
            vehicles,
        }
    }
}
