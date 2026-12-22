//! MQTT 3.1.1 over AWS IoT WebSocket transport (`rumqttc`).

use std::time::{Duration, SystemTime};

use rumqttc::{
    AsyncClient, ConnectReturnCode, ConnectionError, Event, EventLoop, MqttOptions, Packet, QoS,
    SubscribeFilter, SubscribeReasonCode, Transport,
};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{error, warn};

use crate::error::{Error, Result};
use crate::screens::remote_upload::sigv4::{sign_iot_wss_url, AwsCredentials};

const KEEP_ALIVE_PERIOD: Duration = Duration::from_secs(30);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_PACKET_SIZE: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingPublish {
    pub topic: String,
    pub payload: Vec<u8>,
}

#[derive(Clone)]
pub struct AwsIotPublisher {
    client: AsyncClient,
}

impl AwsIotPublisher {
    #[cfg(test)]
    pub fn from_client(client: AsyncClient) -> Self {
        Self { client }
    }

    pub async fn publish_qos1(&self, topic: String, payload: Vec<u8>) -> Result<()> {
        self.client
            .publish(topic, QoS::AtLeastOnce, false, payload)
            .await?;
        Ok(())
    }
}

pub struct PollerGuard(JoinHandle<Result<()>>);

impl PollerGuard {
    pub async fn wait(&mut self) -> Result<()> {
        match (&mut self.0).await {
            Ok(Ok(())) => Err(Error::Io(std::io::Error::from(
                std::io::ErrorKind::UnexpectedEof,
            ))),
            Ok(Err(err)) => Err(err),
            Err(error) => {
                error!("MQTT event loop task panicked due to {error}");
                Err(Error::Io(std::io::Error::from(
                    std::io::ErrorKind::UnexpectedEof,
                )))
            }
        }
    }
}

impl Drop for PollerGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct AwsIotWsSession {
    client: AsyncClient,
    suback_rx: mpsc::Receiver<Vec<SubscribeReasonCode>>,
}

impl AwsIotWsSession {
    pub async fn connect(
        host: String,
        region: String,
        client_id: String,
        creds: AwsCredentials,
        publish_tx: mpsc::Sender<IncomingPublish>,
    ) -> Result<(Self, PollerGuard)> {
        let mut opts = MqttOptions::new(client_id, format!("wss://{host}/mqtt"), 443);
        opts.set_transport(Transport::wss_with_default_config());
        opts.set_request_modifier(move |mut req| {
            let host = host.clone();
            let region = region.clone();
            let creds = creds.clone();
            async move {
                let signed = sign_iot_wss_url(&host, &region, &creds, SystemTime::now());
                *req.uri_mut() = signed
                    .parse()
                    .expect("signed SigV4 URL must be a valid URI");
                req
            }
        });
        opts.set_keep_alive(KEEP_ALIVE_PERIOD);
        opts.set_clean_session(true);
        opts.set_max_packet_size(MAX_PACKET_SIZE, MAX_PACKET_SIZE);
        let (client, mut eventloop) = AsyncClient::new(opts, 64);

        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            let event = tokio::time::timeout(rem, eventloop.poll())
                .await?
                .map_err(map_conn_err)?;
            if matches!(event, Event::Incoming(Packet::ConnAck(_))) {
                break;
            }
        }

        let (suback_tx, suback_rx) = mpsc::channel(8);
        let poller = PollerGuard(tokio::spawn(handle_mqtt_eventloop(
            eventloop, publish_tx, suback_tx,
        )));

        Ok((Self { client, suback_rx }, poller))
    }

    pub async fn subscribe_batch(
        &mut self,
        filters: Vec<String>,
        poller: &mut PollerGuard,
    ) -> Result<()> {
        self.client
            .subscribe_many(
                filters
                    .into_iter()
                    .map(|f| SubscribeFilter::new(f, QoS::AtLeastOnce)),
            )
            .await?;

        tokio::select! {
            res = poller.wait() => res,
            recv = tokio::time::timeout(HANDSHAKE_TIMEOUT, self.suback_rx.recv()) => match recv? {
                Some(codes) if codes.contains(&SubscribeReasonCode::Failure) => {
                    Err(Error::AuthFailed("MQTT SUBACK returned failure (0x80)".into()))
                }
                Some(_) => Ok(()),
                None => poller.wait().await,
            }
        }
    }

    pub fn into_publisher(self) -> AwsIotPublisher {
        AwsIotPublisher {
            client: self.client,
        }
    }
}

async fn handle_mqtt_eventloop(
    mut eventloop: EventLoop,
    publish_tx: mpsc::Sender<IncomingPublish>,
    suback_tx: mpsc::Sender<Vec<SubscribeReasonCode>>,
) -> Result<()> {
    loop {
        match eventloop.poll().await {
            Ok(Event::Incoming(Packet::Publish(p))) => {
                let msg = IncomingPublish {
                    topic: p.topic,
                    payload: p.payload.to_vec(),
                };
                match publish_tx.try_send(msg) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        warn!("Incoming MQTT publish queue is full, dropped");
                    }
                    Err(TrySendError::Closed(_)) => return Ok(()),
                }
            }
            Ok(Event::Incoming(Packet::SubAck(ack))) => {
                let _ = suback_tx.send(ack.return_codes).await;
            }
            Ok(_) => {}
            Err(err) => return Err(map_conn_err(err)),
        }
    }
}

fn map_conn_err(err: ConnectionError) -> Error {
    match err {
        ConnectionError::ConnectionRefused(
            code @ (ConnectReturnCode::BadUserNamePassword | ConnectReturnCode::NotAuthorized),
        ) => Error::AuthFailed(format!("MQTT CONNACK rejected: {code:?}")),
        ConnectionError::Websocket(ref ws) => {
            let msg = ws.to_string();
            if msg.starts_with("HTTP error: 401") || msg.starts_with("HTTP error: 403") {
                Error::AuthFailed(format!("WebSocket rejected: {msg}"))
            } else {
                err.into()
            }
        }
        other => other.into(),
    }
}
