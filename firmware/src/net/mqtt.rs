use core::{num::NonZero, str::FromStr};

use defmt::{error, info, warn};
use embassy_futures::select::{Either, select};
use embassy_net::{IpAddress, IpEndpoint, Stack, tcp::TcpSocket};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::{Duration, Timer};
use rust_mqtt::{
    Bytes,
    buffer::BumpBuffer,
    client::{
        Client,
        event::Event,
        options::{ConnectOptions, PublicationOptions, TopicReference},
    },
    config::SessionExpiryInterval,
    header::FixedHeader,
    types::{MqttBinary, MqttString, TopicName},
};
use static_cell::StaticCell;

use crate::store;

type MqttClient<'c, 's> = Client<'c, 'c, TcpSocket<'s>, BumpBuffer<'c>, 1, 1, 1, 1, 1, 0, 0>;

#[derive(Debug, defmt::Format)]
enum Error {
    TcpConnect(embassy_net::tcp::ConnectError),
    Connect,
    Publish,
    PollHeader,
    PollBody,
}

const CLIENT_BUFFER_LEN: usize = 1024;

const TCP_KEEP_ALIVE_S: u64 = 20;
const TCP_TIMEOUT_S: u64 = TCP_KEEP_ALIVE_S + 10;
const RECONNECT_DELAY_S: u64 = 5;

const MQTT_SERVER: &str = env!("MQTT_SERVER");
const MQTT_PORT: &str = env!("MQTT_PORT");
const MQTT_USER: &str = env!("MQTT_USER");
const MQTT_PWD: &str = env!("MQTT_PWD");
const MQTT_SESSION_EXPIRED_INTERVAL_S: NonZero<u32> = NonZero::new(60u32).unwrap();

static TCP_RX_BUFFER: StaticCell<[u8; 2048]> = StaticCell::new();
static TCP_TX_BUFFER: StaticCell<[u8; 4096]> = StaticCell::new();

const SAMPLE_TOPIC: TopicName<'static> =
    match TopicName::new(MqttString::from_str_unchecked("dewpoint/sample")) {
        Some(t) => t,
        None => panic!("Invalid topic"),
    };
const SAMPLE_PUB_OPT: PublicationOptions =
    PublicationOptions::new(TopicReference::Name(SAMPLE_TOPIC.as_borrowed())).at_least_once();

pub async fn mqtt_task(
    stack: Stack<'static>,
    signal: &'static Signal<CriticalSectionRawMutex, ()>,
) -> ! {
    let mut buf = [0u8; CLIENT_BUFFER_LEN];
    let rx_buf = TCP_RX_BUFFER.init_with(|| [0u8; 2048]);
    let tx_buf = TCP_TX_BUFFER.init_with(|| [0u8; 4096]);

    loop {
        let mut buffer = BumpBuffer::new(&mut buf);
        let mut client = MqttClient::new(&mut buffer);
        let socket = TcpSocket::new(stack, rx_buf, tx_buf);

        match connect(&mut client, socket).await {
            Ok(_) => {
                if let Err(e) = run_session(&mut client, signal).await {
                    error!("MQTT session ended: {:?}", e);
                    abort_connection(&mut client).await;
                    Timer::after_secs(RECONNECT_DELAY_S).await;
                }
            }
            Err(e) => {
                warn!("Failed to connect to mqtt: {:?}", e);
                Timer::after_secs(RECONNECT_DELAY_S).await;
            }
        }
    }
}

async fn run_session<'c, 's>(
    client: &mut MqttClient<'c, 's>,
    signal: &'static Signal<CriticalSectionRawMutex, ()>,
) -> Result<(), Error> {
    loop {
        match select(signal.wait(), client.poll_header()).await {
            Either::First(()) => publish_sample(client).await?,
            Either::Second(Ok(header)) => mqtt_poll(client, header).await?,
            Either::Second(Err(e)) => {
                error!("Failed to poll mqtt header: {:?}", e);
                return Err(Error::PollHeader);
            }
        }
    }
}

async fn abort_connection<'c, 's>(client: &mut MqttClient<'c, 's>) {
    error!("Aborting client connection...");
    if let Err(e) = client.abort().await {
        warn!("Failed to abort client connection: {:?}", e);
    } else {
        error!("Connection aborted");
    }
}

async fn connect<'c, 's>(
    client: &mut MqttClient<'c, 's>,
    mut socket: TcpSocket<'s>,
) -> Result<(), Error> {
    socket.set_timeout(Some(Duration::from_secs(TCP_TIMEOUT_S)));
    socket.set_keep_alive(Some(Duration::from_secs(TCP_KEEP_ALIVE_S)));
    socket
        .connect(IpEndpoint {
            addr: defmt::unwrap!(
                IpAddress::from_str(MQTT_SERVER),
                "Invalid or malformed `MQTT_SERVER`"
            ),
            port: defmt::unwrap!(u16::from_str(MQTT_PORT), "Invalid or malformed `MQTT_PORT`"),
        })
        .await
        .map_err(Error::TcpConnect)?;

    let connect_options = ConnectOptions::new()
        .clean_start()
        .session_expiry_interval(SessionExpiryInterval::Seconds(
            MQTT_SESSION_EXPIRED_INTERVAL_S,
        ))
        .user_name(defmt::unwrap!(
            MqttString::from_str(MQTT_USER),
            "Invalid or malformed `MQTT_USER`"
        ))
        .password(defmt::unwrap!(
            MqttBinary::from_slice(MQTT_PWD.as_bytes()),
            "Invalid or malformed `MQTT_PWD`"
        ));

    if let Err(e) = client
        .connect(
            socket,
            &connect_options,
            Some(MqttString::from_str_unchecked("esp32c3")),
        )
        .await
    {
        error!("Failed to connect to server: {:?}", e);
        if !e.is_recoverable() {
            abort_connection(client).await;
        }
        return Err(Error::Connect);
    }

    Ok(())
}

async fn publish_sample<'c, 's>(client: &mut MqttClient<'c, 's>) -> Result<(), Error> {
    let Some(sample) = store::last() else {
        warn!("No sample after signal");
        return Ok(());
    };

    let mut payload: [u8; 128] = [0; 128];
    let len = defmt::unwrap!(
        serde_json_core::to_slice(&sample, &mut payload),
        "Worst case of `Sample` is 64 bytes"
    );

    match client
        .publish(&SAMPLE_PUB_OPT, Bytes::Borrowed(&payload[..len]))
        .await
    {
        Ok(_) => Ok(()),
        Err(e) if e.is_recoverable() => {
            warn!("Recoverable publish error: {:?}", e);
            Ok(())
        }
        Err(e) => {
            error!("Failed to publish last sample: {:?}", e);
            Err(Error::Publish)
        }
    }
}

async fn mqtt_poll<'c, 's>(
    client: &mut MqttClient<'c, 's>,
    header: FixedHeader,
) -> Result<(), Error> {
    let res = match client.poll_body(header).await {
        Ok(Event::PublishAcknowledged(_)) => {
            info!("Sample published");
            Ok(())
        }
        Ok(other) => {
            warn!("Unhandled MQTT event: {:?}", other);
            Ok(())
        }
        Err(e) => {
            error!("Failed to poll mqtt body: {:?}", e);
            Err(Error::PollBody)
        }
    };

    // SAFETY: no previous references to inner buffer
    unsafe { client.buffer_mut().reset() }

    res
}
