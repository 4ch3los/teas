use cpal::traits::{DeviceTrait, HostTrait};

use crate::{Error, Result};

/// A capture or playback device as shown in the settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
	pub name: String,
	pub is_default: bool,
}

pub(crate) fn device_name(d: &cpal::Device) -> Option<String> {
	d.description().ok().map(|desc| desc.name().to_owned())
}

pub fn input_devices() -> Result<Vec<DeviceInfo>> {
	let host = cpal::default_host();
	let default = host.default_input_device().and_then(|d| device_name(&d));
	let devices = host.input_devices().map_err(|e| Error::Device(e.to_string()))?;
	Ok(devices
		.filter_map(|d| device_name(&d))
		.map(|name| DeviceInfo { is_default: Some(&name) == default.as_ref(), name })
		.collect())
}

pub fn output_devices() -> Result<Vec<DeviceInfo>> {
	let host = cpal::default_host();
	let default = host.default_output_device().and_then(|d| device_name(&d));
	let devices = host.output_devices().map_err(|e| Error::Device(e.to_string()))?;
	Ok(devices
		.filter_map(|d| device_name(&d))
		.map(|name| DeviceInfo { is_default: Some(&name) == default.as_ref(), name })
		.collect())
}

/// Find a device by name, falling back to the system default.
pub(crate) fn find_input(name: Option<&str>) -> Result<cpal::Device> {
	let host = cpal::default_host();
	if let Some(name) = name
		&& let Ok(mut devices) = host.input_devices()
		&& let Some(d) = devices.find(|d| device_name(d).as_deref() == Some(name))
	{
		return Ok(d);
	}
	host.default_input_device().ok_or(Error::NoDevice("input"))
}

pub(crate) fn find_output(name: Option<&str>) -> Result<cpal::Device> {
	let host = cpal::default_host();
	if let Some(name) = name
		&& let Ok(mut devices) = host.output_devices()
		&& let Some(d) = devices.find(|d| device_name(d).as_deref() == Some(name))
	{
		return Ok(d);
	}
	host.default_output_device().ok_or(Error::NoDevice("output"))
}
