// Copyright (c) 2024 Jake Swensen
// SPDX-License-Identifier: MPL-2.0
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at http://mozilla.org/MPL/2.0/.

//! The EMC230x device family is a fan controller with up to five independently
//! controlled PWM fan drivers.

#![no_std]

#[cfg(any(test, feature = "std"))]
extern crate std;

#[cfg(any(test, feature = "alloc"))]
extern crate alloc;

#[cfg(not(any(feature = "sync", feature = "async")))]
compile_error!("You should probably choose at least one of `sync` and `async` features.");

#[cfg(feature = "sync")]
use embedded_hal::i2c::ErrorType;
#[cfg(feature = "sync")]
use embedded_hal::i2c::I2c;
#[cfg(feature = "async")]
use embedded_hal_async::i2c::ErrorType as AsyncErrorType;
#[cfg(feature = "async")]
use embedded_hal_async::i2c::I2c as AsyncI2c;

use core::fmt::{self, Debug, Formatter};
pub use fans::{FanControl, FanDutyCycle, FanRpm, FanSelect};

pub use error::Error;
use registers::*;

mod error;
mod registers;

/// Default I2C address for the EMC2301 device
pub const EMC2301_I2C_ADDR: u8 = 0b0010_1111;

/// Simplified RPM factor for calculating RPM from raw values
///
/// See Equation 4-3, page 17 of the datasheet. ((SIMPLIFIED_RPM_FACTOR * m) / COUNT)
const _SIMPLIFIED_RPM_FACTOR: f64 = 3_932_160.0;

#[cfg(feature = "async")]
/// Fetch a read-only register from the device
macro_rules! register_ro {
    ($get:ident, $return_type:ty) => {
        pub async fn $get(&mut self) -> Result<$return_type, Error> {
            self.read_register::<$return_type>(<$return_type>::ADDRESS)
                .await
        }
    };
}

#[cfg(feature = "async")]
/// Fetch and set a register from the device which applies to all fans
macro_rules! register {
    ($get:ident, $set:ident, $return_type:ty) => {
        pub async fn $get(&mut self) -> Result<$return_type, Error> {
            self.read_register::<$return_type>(<$return_type>::ADDRESS)
                .await
        }

        pub async fn $set(&mut self, value: $return_type) -> Result<(), Error> {
            self.write_register(<$return_type>::ADDRESS, value.into())
                .await?;
            Ok(())
        }
    };
}

#[cfg(feature = "async")]
/// Fetch and set a register from the device which applies to a specific fan
macro_rules! fan_register {
    ($get:ident, $set:ident, $reg_type:ty) => {
        pub async fn $get(&mut self, sel: FanSelect) -> Result<$reg_type, Error> {
            self.valid_fan(sel)?;
            let reg = fan_register_address(sel, <$reg_type>::OFFSET)?;
            let value = self.read_register(reg).await?;
            Ok(value)
        }

        pub async fn $set(&mut self, sel: FanSelect, value: $reg_type) -> Result<(), Error> {
            self.valid_fan(sel)?;
            let reg = fan_register_address(sel, <$reg_type>::OFFSET)?;
            self.write_register(reg, value.into()).await?;
            Ok(())
        }
    };
}

#[cfg(feature = "sync")]
/// Fetch a read-only register from the device
macro_rules! register_ro_sync {
    ($get:ident, $return_type:ty) => {
        pub fn $get(&mut self) -> Result<$return_type, Error> {
            self.read_register::<$return_type>(<$return_type>::ADDRESS)
        }
    };
}

#[cfg(feature = "sync")]
/// Fetch and set a register from the device which applies to all fans
macro_rules! register_sync {
    ($get:ident, $set:ident, $return_type:ty) => {
        pub fn $get(&mut self) -> Result<$return_type, Error> {
            self.read_register::<$return_type>(<$return_type>::ADDRESS)
        }

        pub fn $set(&mut self, value: $return_type) -> Result<(), Error> {
            self.write_register(<$return_type>::ADDRESS, value.into())?;
            Ok(())
        }
    };
}

#[cfg(feature = "sync")]
/// Fetch and set a register from the device which applies to a specific fan
macro_rules! fan_register_sync {
    ($get:ident, $set:ident, $reg_type:ty) => {
        pub fn $get(&mut self, sel: FanSelect) -> Result<$reg_type, Error> {
            self.valid_fan(sel)?;
            let reg = fan_register_address(sel, <$reg_type>::OFFSET)?;
            let value = self.read_register(reg)?;
            Ok(value)
        }

        pub fn $set(&mut self, sel: FanSelect, value: $reg_type) -> Result<(), Error> {
            self.valid_fan(sel)?;
            let reg = fan_register_address(sel, <$reg_type>::OFFSET)?;
            self.write_register(reg, value.into())?;
            Ok(())
        }
    };
}

#[cfg(feature = "async")]
macro_rules! defmt_info_register {
    ($dev:expr, $reg:tt) => {
        let value = $dev.$reg().await?;
        defmt::info!("{}: {:#04x}", stringify!($reg), u8::from(value));
    };
}

#[cfg(feature = "async")]
macro_rules! defmt_info_fan_register {
    ($dev:expr, $reg:tt, $fan:expr) => {
        let value = $dev.$reg(FanSelect($fan)).await?;
        defmt::info!("{}: {:#04x}", stringify!($reg), u8::from(value));
    };
}

#[cfg(feature = "sync")]
macro_rules! defmt_info_register_sync {
    ($dev:expr, $reg:tt) => {
        let value = $dev.$reg()?;
        defmt::info!("{}: {:#04x}", stringify!($reg), u8::from(value));
    };
}

#[cfg(feature = "sync")]
macro_rules! defmt_info_fan_register_sync {
    ($dev:expr, $reg:tt, $fan:expr) => {
        let value = $dev.$reg(FanSelect($fan))?;
        defmt::info!("{}: {:#04x}", stringify!($reg), u8::from(value));
    };
}

/// Manually hack rounding the value because [`core`] doesn't have `round`
///
/// This is a terrible practice. Is there a better way to do this?
///
/// A value above the range becomes [`u8::MAX`].
pub(crate) fn hacky_round(value: f64) -> u8 {
    // Interpret the value as a u8 first to get an integer value
    let raw = value as u8;

    // Reinterpret the integer value as a f64 and compare it to the original value
    if value - raw as f64 >= 0.5 {
        raw.saturating_add(1)
    } else {
        raw
    }
}

/// Manually hack rounding the value because [`core`] doesn't have `round`
///
/// This is a terrible practice. Is there a better way to do this?
///
/// A value above the range becomes [`u16::MAX`].
pub(crate) fn hacky_round_u16(value: f64) -> u16 {
    // Interpret the value as a u16 first to get an integer value
    let raw = value as u16;

    // Reinterpret the integer value as a f64 and compare it to the original value
    if value - raw as f64 >= 0.5 {
        raw.saturating_add(1)
    } else {
        raw
    }
}

/// Largest value of the 13-bit tachometer counter.
const TACH_COUNT_MAX: u16 = 0x1FFF;

/// Counts from here on have the high byte FFh.
///
/// As a target this turns the drive off (datasheet section 6.22). As a reading it is the
/// power-on value and lies below the slowest fan of every RPM range.
const TACH_COUNT_STOPPED: u16 = 0x1FE0;

/// Join the two bytes of a tachometer register pair to the 13-bit count.
fn tach_count(low: u8, high: u8) -> Result<u16, Error> {
    // The device always answers 0 in the lowest three bits; a bus nobody drives reads FFh.
    if low & 0x07 != 0 {
        return Err(Error::RegisterTypeConversion);
    }
    Ok(u16::from_be_bytes([high, low]) >> 3)
}

/// An EMC2301, EMC2302, EMC2303 or EMC2305 fan controller on the I2C bus `I2C`.
#[maybe_async_cfg::maybe(
    sync(feature = "sync", self = "Emc230x"),
    async(feature = "async", keep_self)
)]
pub struct AsyncEmc230x<I2C> {
    /// I2C bus
    i2c: I2C,

    /// I2C address of the device
    address: u8,

    /// Device Product Identifier
    ///
    /// The product identification will determine the number of fans the device supports.
    pid: ProductId,

    /// Configurable number of poles in a fan. Typically 2.
    poles: [u8; 5],
}

#[maybe_async_cfg::maybe(
    sync(feature = "sync", self = "Emc230x"),
    async(feature = "async", keep_self)
)]
impl<I2C> Debug for AsyncEmc230x<I2C> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Emc230x")
            .field("address", &self.address)
            .field("pid", &self.pid)
            .field("poles", &self.poles)
            .finish()
    }
}

#[maybe_async_cfg::maybe(
    sync(
        feature = "sync",
        self = "Emc230x",
        idents(
            AsyncI2c(sync = "I2c"),
            AsyncErrorType(sync = "ErrorType"),
            register_ro(sync = "register_ro_sync"),
            register(sync = "register_sync"),
            fan_register(sync = "fan_register_sync"),
            defmt_info_register(sync = "defmt_info_register_sync"),
            defmt_info_fan_register(sync = "defmt_info_fan_register_sync"),
        )
    ),
    async(feature = "async", keep_self)
)]
impl<I2C: AsyncI2c + AsyncErrorType> AsyncEmc230x<I2C> {
    /// Manufacturer ID
    const MANUFACTURER_ID: u8 = 0x5D;

    /// Tachometer measurement frequency (kHz)
    const TACH_FREQUENCY_HZ: f64 = 32_768.0;

    /// Determine if the device at the specified address is an EMC230x device
    async fn is_emc230x(i2c: &mut I2C, address: u8) -> Result<ProductId, Error> {
        let mfg_id: ManufacturerId = Self::raw_read(i2c, address, ManufacturerId::ADDRESS).await?;
        if mfg_id.mfg_id() == Self::MANUFACTURER_ID {
            let pid: ProductId = Self::raw_read(i2c, address, ProductId::ADDRESS).await?;
            Ok(pid)
        } else {
            Err(Error::InvalidManufacturerId)
        }
    }

    /// Initialize a new EMC230x device at the specified address
    pub async fn new(i2c: I2C, address: u8) -> Result<Self, Error> {
        let mut i2c = i2c;
        let pid = Self::is_emc230x(&mut i2c, address).await?;

        // Assume 2 poles for all fans by default. This is common for most fans and is a safe default.
        let poles = [2; 5];

        // Form the device so that some defaults can be set
        let mut dev = Self {
            i2c,
            address,
            pid,
            poles,
        };

        // Set all fan outputs to push-pull to avoid waveform distortion
        let mut output_cfg = pwm_output_config::PwmOutputConfig::default();
        let count = dev.count();
        for fan in 1..=count {
            output_cfg.push_pull(fan);
        }
        dev.set_pwm_output_config(output_cfg).await?;

        // Set RPM range to 500 RPM for all drives to capture slower fans
        for fan in 1..=count {
            let mut cfg = dev.fan_configuration1(FanSelect(fan)).await?;
            cfg.set_rngx(fan_configuration1::Range::Rpm500);
            dev.set_fan_configuration1(FanSelect(fan), cfg).await?;
        }

        // Device is configured
        Ok(dev)
    }

    /// Get the I2C address of the device
    fn address(&self) -> u8 {
        self.address
    }

    /// Get the number of fans the device supports
    pub fn count(&self) -> u8 {
        self.pid.num_fans()
    }

    /// Get the number of poles for the selected fan (used in RPM calculations)
    pub fn fan_poles(&self, sel: FanSelect) -> Result<u8, Error> {
        self.valid_fan(sel)?;
        Ok(self.poles[sel.0 as usize - 1])
    }

    /// Set the number of poles for the selected fan (used in RPM calculations)
    ///
    /// It is unlikely that this value will need to change unless a non-standard fan is used.
    /// If it does need to change, there are likely other configuration changes that need to
    /// happen as well.
    pub fn set_fan_poles(&mut self, sel: FanSelect, poles: u8) -> Result<(), Error> {
        self.valid_fan(sel)?;
        self.poles[sel.0 as usize - 1] = poles;
        Ok(())
    }

    /// Get the tachometer frequency of the device
    fn tach_freq(&self) -> f64 {
        Self::TACH_FREQUENCY_HZ
    }

    /// Fetch the mode of the fan and the setting the device holds for it
    ///
    /// In RPM mode this is the target and not the measured speed, see [`Self::rpm`].
    pub async fn mode(&mut self, sel: FanSelect) -> Result<FanControl, Error> {
        self.valid_fan(sel)?;
        let config = self.fan_configuration1(sel).await?;

        if config.enagx() {
            let low = self.tach_target_low_byte(sel).await?;
            let high = self.tach_target_high_byte(sel).await?;
            let rpm = self
                .count_to_rpm(sel, tach_count(low.into(), high.into())?)
                .await?;
            Ok(FanControl::Rpm(rpm))
        } else {
            Ok(FanControl::DutyCycle(self.duty_cycle(sel).await?))
        }
    }

    /// Set the mode of the fan
    pub async fn set_mode(&mut self, sel: FanSelect, mode: FanControl) -> Result<(), Error> {
        self.valid_fan(sel)?;
        let mut config = self.fan_configuration1(sel).await?;

        match mode {
            FanControl::DutyCycle(duty) => {
                // Disable RPM mode first if it is enabled.
                //
                // The device appears to set the fan drive with the duty cycle corresponding to the
                // last target RPM set. If the mode bit is set after the duty cycle, the desired
                // duty cycle gets overwritten.
                config.set_enagx(false);
                self.set_fan_configuration1(sel, config).await?;

                self.set_duty_cycle(sel, duty).await?;
            }
            FanControl::Rpm(rpm) => {
                self.set_rpm(sel, rpm).await?;

                config.set_enagx(true);
                self.set_fan_configuration1(sel, config).await?;
            }
        }

        Ok(())
    }

    /// Fetch the current duty cycle of the fan
    pub async fn duty_cycle(&mut self, sel: FanSelect) -> Result<FanDutyCycle, Error> {
        self.valid_fan(sel)?;
        let drive = self.fan_setting(sel).await?;
        let duty = drive.duty_cycle();
        Ok(duty)
    }

    /// Set the duty cycle of the fan
    ///
    /// Values above 100 are full drive.
    pub async fn set_duty_cycle(
        &mut self,
        sel: FanSelect,
        duty: FanDutyCycle,
    ) -> Result<(), Error> {
        self.valid_fan(sel)?;
        let drive = FanDriveSetting::from_duty_cycle(duty);
        self.set_fan_setting(sel, drive).await?;
        Ok(())
    }

    /// Fetch the current RPM of the fan
    ///
    /// A fan that is stopped, or too slow for the tachometer counter, is at 0 RPM.
    pub async fn rpm(&mut self, sel: FanSelect) -> Result<FanRpm, Error> {
        self.valid_fan(sel)?;
        // The high byte has to be read first: this latches the low byte that belongs to it
        // (datasheet section 6.1, "Data Read Interlock").
        let raw_high = self.tach_reading_high_byte(sel).await?;
        let raw_low = self.tach_reading_low_byte(sel).await?;

        self.count_to_rpm(sel, tach_count(raw_low.into(), raw_high.into())?)
            .await
    }

    /// Set the target RPM of the fan
    ///
    /// 0 RPM turns the drive off. A speed that is too low for the tachometer counter (below
    /// 482 RPM for a 2-pole fan in the 500 RPM range) is refused with
    /// [`Error::InvalidRpmCalculation`]. The device itself ignores a target whose count is above
    /// the valid tach count, which is about 502 RPM at power-on (datasheet section 4.4.2).
    pub async fn set_rpm(&mut self, sel: FanSelect, rpm: FanRpm) -> Result<(), Error> {
        self.valid_fan(sel)?;

        let raw = if rpm == 0 {
            TACH_COUNT_MAX
        } else {
            let raw = self.calc_raw_rpm(sel, rpm).await?;
            if raw >= TACH_COUNT_STOPPED {
                return Err(Error::InvalidRpmCalculation);
            }
            raw
        };
        let count = (raw << 3).to_le_bytes();

        self.set_tach_target_low_byte(sel, count[0].into()).await?;
        self.set_tach_target_high_byte(sel, count[1].into()).await?;
        Ok(())
    }

    /// Fetch the current duty cycle and RPM of the fan
    pub async fn report(&mut self, sel: FanSelect) -> Result<(FanDutyCycle, FanRpm), Error> {
        self.valid_fan(sel)?;
        let duty = self.duty_cycle(sel).await?;
        let rpm = self.rpm(sel).await?;
        Ok((duty, rpm))
    }

    /// Minimum configured duty cycle the fan will run at.
    pub async fn min_duty(&mut self, sel: FanSelect) -> Result<FanDutyCycle, Error> {
        self.valid_fan(sel)?;
        let drive = self.minimum_drive(sel).await?;
        Ok(drive.duty_cycle())
    }

    /// Set the minimum duty cycle the fan will run at.
    pub async fn set_min_duty(&mut self, sel: FanSelect, duty: FanDutyCycle) -> Result<(), Error> {
        self.valid_fan(sel)?;
        let drive = FanMinimumDrive::from_duty_cycle(duty);
        self.set_minimum_drive(sel, drive).await?;
        Ok(())
    }

    /// Calculate the RPM of a tachometer count.
    async fn count_to_rpm(&mut self, sel: FanSelect, count: u16) -> Result<FanRpm, Error> {
        if count >= TACH_COUNT_STOPPED {
            return Ok(0);
        }
        self.calc_raw_rpm(sel, count).await
    }

    /// Calculate either the RPM or raw value of the RPM based on the input value.
    async fn calc_raw_rpm(&mut self, sel: FanSelect, value: u16) -> Result<u16, Error> {
        let cfg = self.fan_configuration1(sel).await?;

        let poles = self.fan_poles(sel)? as f64;
        let n = cfg.edgx().num_edges() as f64;
        let m = cfg.rngx().tach_count_multiplier() as f64;
        let f_tach = self.tach_freq();

        let value = ((1.0 / poles) * (n - 1.0)) / (value as f64 * (1.0 / m)) * f_tach * 60.0;
        // Also refuses infinity and NaN, which a value or a pole count of 0 leads to
        if value > 0.0 && value <= f64::from(u16::MAX) {
            Ok(hacky_round_u16(value))
        } else {
            Err(Error::InvalidRpmCalculation)
        }
    }

    /// Write a value to a register on the device
    async fn write_register(&mut self, reg: u8, data: u8) -> Result<(), Error> {
        let addr = self.address();
        let data = [reg, data];
        self.i2c.write(addr, &data).await.map_err(|_| Error::I2c)
    }

    /// Read a value from a register on the device attached to the I2C bus
    async fn raw_read<T: TryFrom<u8>>(i2c: &mut I2C, address: u8, reg: u8) -> Result<T, Error> {
        let mut data = [0];
        i2c.write_read(address, &[reg], data.as_mut_slice())
            .await
            .map_err(|_| Error::I2c)?;

        let data: T = data[0]
            .try_into()
            .map_err(|_| Error::RegisterTypeConversion)?;

        Ok(data)
    }

    /// Read a value from a register on the device
    async fn read_register<T: TryFrom<u8>>(&mut self, reg: u8) -> Result<T, Error> {
        let addr = self.address();
        let data = Self::raw_read(&mut self.i2c, addr, reg).await?;
        Ok(data)
    }

    /// Determine if the fan number is valid by comparing it to the number of fans the device supports.
    fn valid_fan(&self, select: FanSelect) -> Result<(), Error> {
        if select.0 <= self.count() && select.0 != 0 {
            Ok(())
        } else {
            Err(Error::InvalidFan)
        }
    }

    /// Release the I2C bus from the device
    pub fn release(self) -> I2C {
        self.i2c
    }

    // General register access
    register!(config, set_config, Configuration);
    register_ro!(status, FanStatus);
    register_ro!(stall_status, FanStallStatus);
    register_ro!(spin_status, FanSpinStatus);
    register_ro!(drive_fail_status, FanDriveFailStatus);
    register!(interrupt_enable, set_interrupt_enable, FanInterruptEnable);
    register!(pwm_polarity_config, set_pwm_polarity_config, PwmPolarityConfig);
    register!(pwm_output_config, set_pwm_output_config, PwmOutputConfig);
    register!(pwm_base_f45, set_pwm_base_f45, PwmBase45);
    register!(pwm_base_f123, set_pwm_base_f123, PwmBase123);

    // Fan specific register access
    fan_register!(fan_setting, set_fan_setting, FanDriveSetting);
    fan_register!(pwm_divide, set_pwm_divide, PwmDivide);
    fan_register!(fan_configuration1, set_fan_configuration1, FanConfiguration1);
    fan_register!(fan_configuration2, set_fan_configuration2, FanConfiguration2);
    fan_register!(gain, set_gain, PidGain);
    fan_register!(spin_up_configuration, set_spin_up_configuration, FanSpinUpConfig);
    fan_register!(max_step, set_max_step, MaxStepSize);
    fan_register!(minimum_drive, set_minimum_drive, FanMinimumDrive);
    fan_register!(valid_tach_count, set_valid_tach_count, ValidTachCount);
    fan_register!(drive_fail_band_low_byte, set_drive_fail_band_low_byte, DriveFailBandLow);
    fan_register!(drive_fail_band_high_byte, set_drive_fail_band_high_byte, DriveFailBandHigh);
    fan_register!(tach_target_low_byte, set_tach_target_low_byte, TachTargetLow);
    fan_register!(tach_target_high_byte, set_tach_target_high_byte, TachTargetHigh);
    fan_register!(tach_reading_high_byte, set_tach_reading_high_byte, TachReadingHigh);
    fan_register!(tach_reading_low_byte, set_tach_reading_low_byte, TachReadingLow);

    // Chip registers
    register_ro!(software_lock, SoftwareLock);
    register_ro!(product_features, ProductFeatures);
    register_ro!(product_id, ProductId);

    /// Dump all the info and registers from the EMC230x Device
    pub async fn dump_info(&mut self) -> Result<(), Error> {
        let count = self.count();

        defmt::info!("Address: {:#04x}", self.address());
        defmt::info!("Fan Count: {}", count);

        defmt_info_register!(self, software_lock);
        defmt_info_register!(self, product_features);
        defmt_info_register!(self, product_id);

        defmt_info_register!(self, config);
        defmt_info_register!(self, status);
        defmt_info_register!(self, stall_status);
        defmt_info_register!(self, spin_status);
        defmt_info_register!(self, drive_fail_status);
        defmt_info_register!(self, interrupt_enable);
        defmt_info_register!(self, pwm_polarity_config);
        defmt_info_register!(self, pwm_output_config);
        defmt_info_register!(self, pwm_base_f45);
        defmt_info_register!(self, pwm_base_f123);

        for fan in 1..=count {
            defmt::info!("Fan: {} ----------------------", fan);
            defmt_info_fan_register!(self, fan_setting, fan);
            defmt_info_fan_register!(self, pwm_divide, fan);
            defmt_info_fan_register!(self, fan_configuration1, fan);
            defmt_info_fan_register!(self, fan_configuration2, fan);
            defmt_info_fan_register!(self, gain, fan);
            defmt_info_fan_register!(self, spin_up_configuration, fan);
            defmt_info_fan_register!(self, max_step, fan);
            defmt_info_fan_register!(self, minimum_drive, fan);
            defmt_info_fan_register!(self, valid_tach_count, fan);
            defmt_info_fan_register!(self, drive_fail_band_low_byte, fan);
            defmt_info_fan_register!(self, drive_fail_band_high_byte, fan);
            defmt_info_fan_register!(self, tach_target_low_byte, fan);
            defmt_info_fan_register!(self, tach_target_high_byte, fan);
            defmt_info_fan_register!(self, tach_reading_high_byte, fan);
            defmt_info_fan_register!(self, tach_reading_low_byte, fan);
        }

        Ok(())
    }
}

#[cfg(all(test, feature = "async"))]
mod tests {
    use super::*;
    use crate::AsyncEmc230x as Emc230x;
    use embedded_hal_mock::eh1::i2c::{Mock as I2cMock, Transaction as I2cTransaction};
    use std::{vec, vec::Vec};

    use crate::registers::tach_reading::TachReading;

    /// Transaction expectation builder for a [`Emc230x`] device.
    #[derive(Clone, Debug)]
    struct Emc230xExpectationBuilder {
        address: u8,
        _product_id: ProductId,
        transactions: Vec<I2cTransaction>,
    }

    impl Emc230xExpectationBuilder {
        /// Create expectations for a mock [`Emc230x`] device that has not been initialized.
        fn new(address: u8, pid: ProductId) -> Self {
            let mut transactions = vec![
                I2cTransaction::write_read(address, vec![ManufacturerId::ADDRESS], vec![0x5D]),
                I2cTransaction::write_read(address, vec![ProductId::ADDRESS], vec![pid.into()]),
            ];

            // Set the output configuration to push-pull for all fans
            let mut output_cfg = 0x00_u8;
            for fan in 1..=pid.num_fans() {
                output_cfg |= 1 << (fan - 1);
            }
            transactions
                .push(I2cTransaction::write(address, vec![PwmOutputConfig::ADDRESS, output_cfg]));

            for fan in 1..=pid.num_fans() {
                transactions.push(I2cTransaction::write_read(
                    address,
                    vec![FanConfiguration1::fan_address(FanSelect(fan))
                        .expect("Could not set fan address")],
                    vec![FanConfiguration1::default().into()],
                ));

                transactions.push(I2cTransaction::write(
                    address,
                    vec![
                        FanConfiguration1::fan_address(FanSelect(fan))
                            .expect("Could not set fan address"),
                        0x0B,
                    ],
                ));
            }

            Self {
                address,
                _product_id: pid,
                transactions,
            }
        }

        /// Set expectations to retrieve the duty cycle of a fan.
        fn duty_cycle(&mut self, select: FanSelect, duty_cycle: u8) {
            let raw = FanDriveSetting::from_duty_cycle(duty_cycle);

            self.transactions.push(I2cTransaction::write_read(
                self.address,
                vec![FanDriveSetting::fan_address(select).expect("Could not set fan address")],
                vec![raw.into()],
            ));
        }

        /// Set expectations to retrieve the RPM of a fan.
        fn rpm(&mut self, select: FanSelect, rpm: u16) {
            let mut default_cfg = FanConfiguration1::default();
            default_cfg.set_rngx(fan_configuration1::Range::Rpm500);

            let raw = (_SIMPLIFIED_RPM_FACTOR * default_cfg.rngx().tach_count_multiplier() as f64
                / rpm as f64) as u16;
            let count: TachReading = TachReading::from(raw);

            self.transactions.push(I2cTransaction::write_read(
                self.address,
                vec![TachReadingHigh::fan_address(select).expect("Could not set fan address")],
                vec![count.raw_high()],
            ));

            self.transactions.push(I2cTransaction::write_read(
                self.address,
                vec![TachReadingLow::fan_address(select).expect("Could not set fan address")],
                vec![count.raw_low()],
            ));

            self.transactions.push(I2cTransaction::write_read(
                self.address,
                vec![FanConfiguration1::fan_address(select).expect("Could not set fan address")],
                vec![default_cfg.into()],
            ));
        }

        fn build(self) -> Vec<I2cTransaction> {
            self.transactions
        }
    }

    #[tokio::test]
    async fn new() {
        let expectations =
            Emc230xExpectationBuilder::new(EMC2301_I2C_ADDR, ProductId::Emc2301).build();

        let i2c = I2cMock::new(&expectations);
        let dev = Emc230x::new(i2c, EMC2301_I2C_ADDR)
            .await
            .expect("Could not create device");

        let mut i2c = dev.release();
        i2c.done();
    }

    #[tokio::test]
    async fn get_duty_cycle() {
        let expected_duty_cycle = [100, 75, 50, 25, 0];

        let mut expectations = Emc230xExpectationBuilder::new(EMC2301_I2C_ADDR, ProductId::Emc2301);

        for value in expected_duty_cycle {
            expectations.duty_cycle(FanSelect(1), value);
        }

        let expectations = expectations.build();

        let i2c = I2cMock::new(&expectations);
        let mut dev = Emc230x::new(i2c, EMC2301_I2C_ADDR)
            .await
            .expect("Could not create device");

        for expected in expected_duty_cycle {
            let result = dev
                .duty_cycle(FanSelect(1))
                .await
                .expect("Could not get duty cycle");
            assert_eq!(expected, result);
        }

        let mut i2c = dev.release();
        i2c.done();
    }

    #[tokio::test]
    async fn get_rpm() {
        let expected_rpm: [u16; 15_500] = core::array::from_fn(|i| (i + 500) as u16);
        let mut expectations = Emc230xExpectationBuilder::new(EMC2301_I2C_ADDR, ProductId::Emc2301);

        for value in expected_rpm {
            expectations.rpm(FanSelect(1), value);
        }

        let expectations = expectations.build();

        let i2c = I2cMock::new(&expectations);
        let mut dev = Emc230x::new(i2c, EMC2301_I2C_ADDR)
            .await
            .expect("Could not create device");

        for expected in expected_rpm {
            let result = dev.rpm(FanSelect(1)).await.expect("Could not get RPM");

            // Allow a ±1% margin of error due to count step size varying over different settings
            let range = std::ops::Range {
                start: expected as f64 * 0.99,
                end: expected as f64 * 1.01,
            };
            assert!(
                range.contains(&(result as f64)),
                "RPM was out of expected range; Expected: {} in Range: {:?} Got: {}",
                expected,
                range,
                result
            );
        }

        let mut i2c = dev.release();
        i2c.done();
    }

    #[tokio::test]
    async fn valid_fan() {
        let expectations = Emc230xExpectationBuilder::new(EMC2301_I2C_ADDR, ProductId::Emc2301);
        let expectations = expectations.build();
        let i2c = I2cMock::new(&expectations);
        let dev = Emc230x::new(i2c, EMC2301_I2C_ADDR)
            .await
            .expect("Could not create device");

        let result = dev.valid_fan(FanSelect(1));
        assert!(result.is_ok());

        let result = dev.valid_fan(FanSelect(0));
        assert!(result.is_err());

        let result = dev.valid_fan(FanSelect(6));
        assert!(result.is_err());

        let mut i2c = dev.release();
        i2c.done();
    }
}

#[cfg(all(test, feature = "sync"))]
mod blocking_tests {
    use super::*;
    use embedded_hal_mock::eh1::i2c::{Mock, Transaction};
    use std::{vec, vec::Vec};

    const ADDR: u8 = EMC2301_I2C_ADDR;
    /// Fan configuration 1 as `new` leaves it: 500 RPM range, 5 edges.
    const CONFIG: u8 = 0x0B;

    fn read(reg: u8, value: u8) -> Transaction {
        Transaction::write_read(ADDR, vec![reg], vec![value])
    }

    fn write(reg: u8, value: u8) -> Transaction {
        Transaction::write(ADDR, vec![reg, value])
    }

    /// Run `f` against an opened device whose bus then expects exactly `traffic`.
    #[track_caller]
    fn with_device<R>(
        pid: ProductId,
        traffic: &[Transaction],
        f: impl FnOnce(&mut Emc230x<Mock>) -> R,
    ) -> R {
        let fans = pid.num_fans();
        let mut all = vec![read(0xFE, 0x5D), read(0xFD, pid.into())];
        all.push(write(0x2B, ((1u16 << fans) - 1) as u8));
        for fan in 1..=fans {
            let reg = FanConfiguration1::fan_address(FanSelect(fan)).unwrap();
            all.extend([read(reg, 0x2B), write(reg, CONFIG)]);
        }
        all.extend_from_slice(traffic);
        let mut dev = Emc230x::new(Mock::new(&all), ADDR).unwrap();
        let result = f(&mut dev);
        dev.release().done();
        result
    }

    /// The bus traffic of one tachometer reading of fan 1.
    ///
    /// The high byte comes first: reading it latches the low byte that belongs to it
    /// (datasheet section 6.1, "Data Read Interlock").
    fn tach(count: u16) -> Vec<Transaction> {
        let [high, low] = (count << 3).to_be_bytes();
        vec![read(0x3E, high), read(0x3F, low)]
    }

    #[test]
    fn rpm_reads_the_high_byte_first() {
        // Datasheet section 4.3: a 2-pole fan at 3000 RPM counts about 1310.
        let mut traffic = tach(1310);
        traffic.push(read(0x32, CONFIG));
        let rpm = with_device(ProductId::Emc2301, &traffic, |dev| dev.rpm(FanSelect(1)).unwrap());
        assert_eq!(rpm, 3002);
    }

    #[test]
    fn a_fan_that_does_not_turn_is_at_0_rpm() {
        // Power-on value of the reading registers and end of the 13-bit count.
        let rpm =
            with_device(ProductId::Emc2301, &tach(0x1FFF), |dev| dev.rpm(FanSelect(1)).unwrap());
        assert_eq!(rpm, 0);
    }

    #[test]
    fn a_word_that_is_no_tach_reading_is_an_error() {
        // Nobody drives the bus: bits 2:0 of the low byte always read 0 on the device.
        let undriven = [read(0x3E, 0xFF), read(0x3F, 0xFF)];
        assert!(with_device(ProductId::Emc2301, &undriven, |dev| dev.rpm(FanSelect(1))).is_err());
        // The bus is held low.
        let mut low = tach(0);
        low.push(read(0x32, CONFIG));
        assert!(with_device(ProductId::Emc2301, &low, |dev| dev.rpm(FanSelect(1))).is_err());
    }

    #[test]
    fn a_duty_cycle_above_100_percent_is_full_drive() {
        for duty in [100, 101, 150, 255] {
            with_device(
                ProductId::Emc2301,
                &[
                    read(0x32, CONFIG),
                    write(0x32, CONFIG),
                    write(0x30, 0xFF),
                    write(0x38, 0xFF),
                ],
                |dev| {
                    dev.set_mode(FanSelect(1), FanControl::DutyCycle(duty))
                        .unwrap();
                    dev.set_min_duty(FanSelect(1), duty).unwrap();
                },
            );
        }
    }

    #[test]
    fn every_duty_cycle_reads_back_as_written() {
        for duty in 0..=100 {
            assert_eq!(FanDriveSetting::from_duty_cycle(duty).duty_cycle(), duty);
        }
    }

    #[test]
    fn a_target_of_0_rpm_stops_the_drive() {
        // Datasheet section 6.22: a target of FFh sets the drive to 0 %.
        with_device(ProductId::Emc2301, &[write(0x3C, 0xF8), write(0x3D, 0xFF)], |dev| {
            dev.set_rpm(FanSelect(1), 0).unwrap()
        });
    }

    #[test]
    fn a_target_the_counter_cannot_hold_is_refused() {
        for rpm in [1, 100, 400, 481] {
            with_device(ProductId::Emc2301, &[read(0x32, CONFIG)], |dev| {
                assert!(dev.set_rpm(FanSelect(1), rpm).is_err(), "{rpm} RPM")
            });
        }
    }

    #[test]
    fn the_mode_reads_back() {
        with_device(ProductId::Emc2301, &[read(0x32, CONFIG), read(0x30, 0xBF)], |dev| {
            assert!(matches!(dev.mode(FanSelect(1)), Ok(FanControl::DutyCycle(75))))
        });

        // ENAG is bit 7 of the fan configuration 1
        let rpm = CONFIG | 0x80;
        let [high, low] = (1311u16 << 3).to_be_bytes();
        with_device(
            ProductId::Emc2301,
            &[
                read(0x32, rpm),
                read(0x3C, low),
                read(0x3D, high),
                read(0x32, rpm),
            ],
            |dev| assert!(matches!(dev.mode(FanSelect(1)), Ok(FanControl::Rpm(2999)))),
        );

        with_device(
            ProductId::Emc2301,
            &[read(0x32, rpm), read(0x3C, 0xF8), read(0x3D, 0xFF)],
            |dev| assert!(matches!(dev.mode(FanSelect(1)), Ok(FanControl::Rpm(0)))),
        );
    }

    #[test]
    fn a_target_is_written_low_byte_first() {
        // 3000 RPM = 1311 counts; the device applies it with the high byte.
        let [high, low] = (1311u16 << 3).to_be_bytes();
        with_device(
            ProductId::Emc2301,
            &[read(0x32, CONFIG), write(0x3C, low), write(0x3D, high)],
            |dev| dev.set_rpm(FanSelect(1), 3000).unwrap(),
        );
    }

    #[test]
    fn every_fan_has_its_own_pole_count() {
        with_device(ProductId::Emc2305, &[], |dev| {
            for fan in 1..=5 {
                dev.set_fan_poles(FanSelect(fan), fan).unwrap();
            }
            for fan in 1..=5 {
                assert_eq!(dev.fan_poles(FanSelect(fan)).unwrap(), fan);
            }
            assert!(dev.set_fan_poles(FanSelect(6), 2).is_err());
            assert!(dev.set_fan_poles(FanSelect(0), 2).is_err());
        });
    }
}
