use embedded_hal_async::{
    delay::DelayNs,
    i2c::{I2c, SevenBitAddress},
};
use serde::Serialize;

pub const I2C_ADDR: SevenBitAddress = 0x38;
const MEASURE_MAX_ATTEMPTS: u8 = 5;

#[repr(transparent)]
pub struct StatusReg(u8);

impl StatusReg {
    const BUSY_IND_MASK: u8 = 0x80;
    const CAL_EN_MASK: u8 = 0x8;
    const INIT_MASK: u8 = Self::CAL_EN_MASK | 0x10;

    pub const fn is_busy(&self) -> bool {
        self.0 & Self::BUSY_IND_MASK != 0
    }

    pub const fn is_calibrated(&self) -> bool {
        self.0 & Self::CAL_EN_MASK != 0
    }

    pub const fn is_initialized(&self) -> bool {
        self.0 & Self::INIT_MASK == Self::INIT_MASK
    }
}

#[repr(u8)]
enum Commands {
    GetStatus = 0x71,
    TriggerMeasurement = 0xAC,
}

impl From<Commands> for u8 {
    fn from(val: Commands) -> Self {
        val as u8
    }
}

/// Raw sensor readings: 20-bit values as returned by the AHT20.
/// The `defmt::Format` impl prints them converted to °C and %RH.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Measurement {
    #[serde(rename = "t")]
    pub temperature: u32,
    #[serde(rename = "rh")]
    pub relative_humidity: u32,
}

impl Measurement {
    const DENOMINATOR: f32 = (1 << 20) as f32;

    const fn raw_to_rh(raw_rh: u32) -> f32 {
        (raw_rh as f32 / Self::DENOMINATOR) * 100.
    }

    const fn raw_to_c(raw_temp: u32) -> f32 {
        (raw_temp as f32 / Self::DENOMINATOR) * 200. - 50.
    }
}

impl defmt::Format for Measurement {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(
            fmt,
            "Measurement {{ temperature: {=f32}°C, relative_humidity: {=f32}%RH }}",
            Self::raw_to_c(self.temperature),
            Self::raw_to_rh(self.relative_humidity),
        )
    }
}

#[derive(Debug, defmt::Format)]
pub enum Error<E> {
    I2c(E),
    NotCalibrated,
    Timeout,
}

pub struct Aht20<B: I2c, T: DelayNs> {
    i2c: B,
    tim: T,
}

impl<B: I2c, T: DelayNs> Aht20<B, T> {
    pub fn new(bus: B, timer: T) -> Self {
        Self {
            i2c: bus,
            tim: timer,
        }
    }

    pub async fn init(&mut self) -> Result<(), Error<B::Error>> {
        self.tim.delay_ms(100).await;

        let status = self.get_status().await?;
        if !status.is_initialized() {
            return Err(Error::NotCalibrated);
        }

        self.tim.delay_ms(10).await;
        Ok(())
    }

    pub async fn get_status(&mut self) -> Result<StatusReg, Error<B::Error>> {
        let mut rbuf: [u8; 1] = [0];
        self.i2c
            .write_read(I2C_ADDR, &[Commands::GetStatus.into()], &mut rbuf)
            .await
            .map_err(Error::I2c)?;

        Ok(StatusReg(rbuf[0]))
    }

    pub async fn measure(&mut self) -> Result<Measurement, Error<B::Error>> {
        self.i2c
            .write(I2C_ADDR, &[Commands::TriggerMeasurement.into(), 0x33, 0x00])
            .await
            .map_err(Error::I2c)?;

        self.tim.delay_ms(80).await;

        let mut attempts = 0;
        let mut buf: [u8; 6] = [0; 6];

        loop {
            self.i2c
                .read(I2C_ADDR, &mut buf)
                .await
                .map_err(Error::I2c)?;

            let status = StatusReg(buf[0]);

            if !status.is_busy() {
                return Ok(Measurement {
                    temperature: u32::from_be_bytes([0, buf[3], buf[4], buf[5]]) & 0xFFFFF,
                    relative_humidity: u32::from_be_bytes([0, buf[1], buf[2], buf[3]]) >> 4,
                });
            }

            if attempts >= MEASURE_MAX_ATTEMPTS {
                return Err(Error::Timeout);
            }

            attempts += 1;
            self.tim.delay_ms(20).await;
        }
    }
}
