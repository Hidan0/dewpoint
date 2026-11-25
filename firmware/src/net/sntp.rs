use core::net::{IpAddr, SocketAddr};

use defmt::info;
use embassy_net::{
    Stack,
    dns::DnsQueryType,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::Duration;
use esp_hal::rtc_cntl::Rtc;
use sntpc::{NtpContext, NtpTimestampGenerator};
use sntpc_net_embassy::UdpSocketWrapper;

use crate::net::Error;

const NTP_SERVER: &str = "pool.ntp.org";

#[derive(Clone, Copy)]
struct Timestamp<'a> {
    rtc: &'a Rtc<'a>,
    current_time_us: u64,
}

impl NtpTimestampGenerator for Timestamp<'_> {
    fn init(&mut self) {
        self.current_time_us = self.rtc.current_time_us();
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

pub async fn update_time(
    stack: Stack<'static>,
    ntp_addr: IpAddr,
    rtc: &esp_hal::rtc_cntl::Rtc<'static>,
) -> Result<(), Error> {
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

    if let Err(e) = socket.bind(5173) {
        return Err(Error::UdpSocketBind(e));
    }

    let socket = UdpSocketWrapper::new(socket);

    match embassy_time::with_timeout(
        Duration::from_secs(10),
        sntpc::get_time(
            SocketAddr::from((ntp_addr, 123)),
            &socket,
            NtpContext::new(Timestamp {
                rtc,
                current_time_us: 0,
            }),
        ),
    )
    .await
    {
        Ok(res) => match res {
            Ok(time) => {
                let prev = rtc.current_time_us();
                rtc.set_current_time_us(
                    (time.seconds * 1_000_000) + ((time.seconds_fraction as u64 * 1_000_000) >> 32),
                );

                info!("Updated current time: {}.", rtc.current_time_us(),);
                info!("Previous was: {}.", prev);

                Ok(())
            }
            Err(_) => Err(Error::FailedToAcquireTime),
        },
        Err(e) => Err(Error::Timeout(e)),
    }
}
