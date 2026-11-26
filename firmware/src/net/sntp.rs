use core::{
    cell::Cell,
    net::{IpAddr, SocketAddr},
};

use critical_section::Mutex;
use defmt::{debug, info};
use embassy_net::{
    Stack,
    dns::DnsQueryType,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Duration, Instant};
use sntpc::{NtpContext, NtpTimestampGenerator};
use sntpc_net_embassy::UdpSocketWrapper;

use crate::net::Error;

const NTP_SERVER: &str = "pool.ntp.org";
const NTP_PORT: u16 = 5173;
static TIME: Mutex<Cell<Option<Time>>> = Mutex::new(Cell::new(None));

#[derive(Clone, Copy)]
struct Time {
    unix_epoch: u64,
    instant: Instant,
}

#[derive(Clone, Copy)]
struct Timestamp {
    current_time_us: u64,
}

impl NtpTimestampGenerator for Timestamp {
    fn init(&mut self) {
        self.current_time_us = current_time().unwrap_or_else(|| Instant::now().as_micros());
    }

    fn timestamp_sec(&self) -> u64 {
        self.current_time_us / 1_000_000
    }

    fn timestamp_subsec_micros(&self) -> u32 {
        (self.current_time_us % 1_000_000) as u32
    }
}

pub async fn get_ntp_addr(stack: Stack<'static>) -> Result<IpAddr, Error> {
    let ntp_addr: IpAddr = match stack.dns_query(NTP_SERVER, DnsQueryType::A).await {
        Ok(addrs) => {
            if addrs.is_empty() {
                return Err(Error::FailedToAcquireDnsAddr);
            }

            addrs[0].into()
        }
        Err(e) => return Err(Error::DnsQuery(e)),
    };
    info!("NTP address: {}", ntp_addr);

    Ok(ntp_addr)
}

pub async fn update_time(stack: Stack<'static>) -> Result<(), Error> {
    let ntp_addr = get_ntp_addr(stack).await?;

    let mut rx_meta = [PacketMetadata::EMPTY; 16];
    let mut rx_buffer = [0; 48];
    let mut tx_meta = [PacketMetadata::EMPTY; 16];
    let mut tx_buffer = [0; 48];

    let mut socket = UdpSocket::new(
        stack,
        &mut rx_meta,
        &mut rx_buffer,
        &mut tx_meta,
        &mut tx_buffer,
    );

    socket.bind(NTP_PORT).map_err(Error::UdpSocketBind)?;
    let socket = UdpSocketWrapper::new(socket);

    match embassy_time::with_timeout(
        Duration::from_secs(10),
        sntpc::get_time(
            SocketAddr::from((ntp_addr, 123)),
            &socket,
            NtpContext::new(Timestamp { current_time_us: 0 }),
        ),
    )
    .await
    {
        Ok(res) => match res {
            Ok(time) => {
                let current_epoch =
                    (time.seconds * 1_000_000) + ((time.seconds_fraction as u64 * 1_000_000) >> 32);
                let now = Instant::now();

                let prev = critical_section::with(|cs| {
                    TIME.borrow(cs).replace(Some(Time {
                        unix_epoch: current_epoch,
                        instant: now,
                    }))
                });

                if let Some(prev_time) = prev {
                    debug!(
                        "Deviation: {}us",
                        current_epoch as i64
                            - (prev_time.unix_epoch as i64
                                + (now.as_micros() as i64 - prev_time.instant.as_micros() as i64))
                    );
                }

                Ok(())
            }
            Err(_) => Err(Error::FailedToAcquireTime),
        },
        Err(e) => Err(Error::Timeout(e)),
    }
}

pub fn current_time() -> Option<u64> {
    critical_section::with(|cs| {
        TIME.borrow(cs)
            .get()
            .map(|time| time.unix_epoch + (Instant::now() - time.instant).as_micros())
    })
}
