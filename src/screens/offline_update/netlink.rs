//! Netlink link and ARP neighbor watcher for `offline-update`.

use std::future::Future;
use std::net::Ipv4Addr;

use futures_util::{StreamExt, TryStreamExt};
use netlink_packet_core::NetlinkPayload;
use netlink_packet_route::link::{LinkAttribute, LinkFlag, State as OperState};
use netlink_packet_route::neighbour::{NeighbourAddress, NeighbourAttribute, NeighbourState};
use netlink_packet_route::RouteNetlinkMessage;
use netlink_sys::{AsyncSocket, SocketAddr};
use tokio::sync::mpsc;
use tracing::error;

use crate::screens::offline_update::Msg;

const RTMGRP_LINK_NEIGH: u32 = 1 | 4;

pub fn open(
    iface: String,
    target_ip: Ipv4Addr,
    tx: mpsc::Sender<Msg>,
) -> (impl Future<Output = ()>, impl Future<Output = ()>) {
    let (netlink_conn, netlink_events) = match rtnetlink::new_connection() {
        Ok((mut conn, handle, messages)) => {
            if let Err(error) = conn
                .socket_mut()
                .socket_mut()
                .bind(&SocketAddr::new(0, RTMGRP_LINK_NEIGH))
            {
                error!("Failed to bind netlink multicast groups due to {error}");
                (None, None)
            } else {
                (Some(conn), Some((handle, messages)))
            }
        }
        Err(error) => {
            error!("Failed to open netlink socket due to {error}");
            (None, None)
        }
    };

    let handle_netlink_connection = async move {
        match netlink_conn {
            Some(conn) => conn.await,
            None => std::future::pending().await,
        }
    };

    let handle_netlink_events = async move {
        let Some((handle, mut messages)) = netlink_events else {
            std::future::pending::<()>().await;
            return;
        };
        let mut tracked_ifindex = None;

        let mut links = handle.link().get().match_name(iface.clone()).execute();
        if let Ok(Some(link)) = links.try_next().await {
            tracked_ifindex = Some(link.header.index);
            let _ = tx
                .send(Msg::LinkChanged(is_link_up(
                    &link.header.flags,
                    &link.attributes,
                )))
                .await;
        }
        if let Some(ifindex) = tracked_ifindex {
            let mut neighs = handle
                .neighbours()
                .get()
                .set_family(rtnetlink::IpVersion::V4)
                .execute();
            let mut reachable = false;
            while let Ok(Some(n)) = neighs.try_next().await {
                if n.header.ifindex == ifindex
                    && neigh_matches_ip(&n.attributes, target_ip)
                    && is_neigh_reachable(n.header.state)
                {
                    reachable = true;
                    break;
                }
            }
            let _ = tx.send(Msg::ArpChanged(reachable)).await;
        }

        while let Some((packet, _)) = messages.next().await {
            let NetlinkPayload::InnerMessage(inner) = packet.payload else {
                continue;
            };
            match inner {
                RouteNetlinkMessage::NewLink(link) => {
                    let matched = link
                        .attributes
                        .iter()
                        .any(|a| matches!(a, LinkAttribute::IfName(n) if n == &iface));
                    if matched || tracked_ifindex == Some(link.header.index) {
                        tracked_ifindex = Some(link.header.index);
                        let _ = tx
                            .send(Msg::LinkChanged(is_link_up(
                                &link.header.flags,
                                &link.attributes,
                            )))
                            .await;
                    }
                }
                RouteNetlinkMessage::DelLink(link)
                    if tracked_ifindex == Some(link.header.index) =>
                {
                    tracked_ifindex = None;
                    let _ = tx.send(Msg::LinkChanged(false)).await;
                    let _ = tx.send(Msg::ArpChanged(false)).await;
                }
                RouteNetlinkMessage::NewNeighbour(n)
                    if tracked_ifindex == Some(n.header.ifindex)
                        && neigh_matches_ip(&n.attributes, target_ip) =>
                {
                    let _ = tx
                        .send(Msg::ArpChanged(is_neigh_reachable(n.header.state)))
                        .await;
                }
                RouteNetlinkMessage::DelNeighbour(n)
                    if tracked_ifindex == Some(n.header.ifindex)
                        && neigh_matches_ip(&n.attributes, target_ip) =>
                {
                    let _ = tx.send(Msg::ArpChanged(false)).await;
                }
                _ => {}
            }
        }
    };

    (handle_netlink_connection, handle_netlink_events)
}

fn is_link_up(flags: &[LinkFlag], attrs: &[LinkAttribute]) -> bool {
    flags.contains(&LinkFlag::LowerUp)
        || attrs
            .iter()
            .any(|a| matches!(a, LinkAttribute::OperState(OperState::Up)))
}

fn neigh_matches_ip(attrs: &[NeighbourAttribute], target: Ipv4Addr) -> bool {
    attrs.iter().any(|a| {
        matches!(a, NeighbourAttribute::Destination(NeighbourAddress::Inet(ip)) if *ip == target)
    })
}

fn is_neigh_reachable(state: NeighbourState) -> bool {
    matches!(
        state,
        NeighbourState::Reachable
            | NeighbourState::Stale
            | NeighbourState::Delay
            | NeighbourState::Probe
    )
}
