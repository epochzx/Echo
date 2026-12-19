use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATE_DISABLED, DEVICE_STATE_UNPLUGGED, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::core::{PWSTR, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Output,
    Input,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    // windows endpoint id stored in settings
    pub id: String,
    pub name: String,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Devices {
    // empty if no default device
    pub default: String,
    // sorted by name, includes disabled and unplugged
    pub all: Vec<Device>,
}

impl Devices {
    fn device(&self, id: &str) -> Option<&Device> {
        self.all.iter().find(|device| device.id == id)
    }

    // empty setting means windows default
    pub fn label(&self, setting: &str) -> String {
        if setting.is_empty() {
            return match self.device(&self.default) {
                Some(device) => format!("Windows Default ({})", device.name),
                None => "Windows Default".to_owned(),
            };
        }
        match self.device(setting) {
            Some(device) if device.connected => device.name.clone(),
            Some(device) => format!("{} (not connected)", device.name),
            None => "Unknown device (not connected)".to_owned(),
        }
    }

    // returns (stored id, display label), appending disconnected current setting if needed
    pub fn choices(&self, setting: &str) -> Vec<(String, String)> {
        let mut choices = vec![(String::new(), self.label(""))];
        choices.extend(
            self.all
                .iter()
                .filter(|device| device.connected)
                .map(|device| (device.id.clone(), device.name.clone())),
        );
        if !choices.iter().any(|(stored, _)| stored == setting) {
            choices.push((setting.to_owned(), self.label(setting)));
        }
        choices
    }
}

pub fn devices(kind: Kind) -> Devices {
    unsafe {
        // uninitialize only if call initialized com
        let entered = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices = list(kind).unwrap_or_default();
        if entered.is_ok() {
            CoUninitialize();
        }
        devices
    }
}

unsafe fn list(kind: Kind) -> Result<Devices> {
    let flow = match kind {
        Kind::Output => eRender,
        Kind::Input => eCapture,
    };
    // exclude not-present historical endpoints
    let listed =
        DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0 | DEVICE_STATE_UNPLUGGED.0);
    unsafe {
        let windows: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let default = windows
            .GetDefaultAudioEndpoint(flow, eConsole)
            .and_then(|device| device.GetId())
            .map(|id| take_string(id))
            .unwrap_or_default();
        let found = windows.EnumAudioEndpoints(flow, listed)?;
        let mut all = Vec::new();
        for index in 0..found.GetCount()? {
            let Ok(device) = found.Item(index) else {
                continue;
            };
            let Ok(id) = device.GetId() else {
                continue;
            };
            all.push(Device {
                id: take_string(id),
                name: name(&device),
                connected: device.GetState() == Ok(DEVICE_STATE_ACTIVE),
            });
        }
        all.sort_by_cached_key(|device| (device.name.to_lowercase(), device.id.clone()));
        Ok(Devices { default, all })
    }
}

unsafe fn name(device: &IMMDevice) -> String {
    unsafe {
        device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
            .map(|value| value.to_string())
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Unnamed device".to_owned())
    }
}

// copies com-allocated string and frees it
unsafe fn take_string(text: PWSTR) -> String {
    unsafe {
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as _));
        copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str, connected: bool) -> Device {
        Device {
            id: id.to_owned(),
            name: name.to_owned(),
            connected,
        }
    }

    fn outputs() -> Devices {
        Devices {
            default: "headset".to_owned(),
            all: vec![
                device("headset", "Headphones (Arctis Nova)", true),
                device(
                    "monitor",
                    "LG ULTRAGEAR (NVIDIA High Definition Audio)",
                    false,
                ),
                device("speakers", "Speakers (Realtek(R) Audio)", true),
            ],
        }
    }

    #[test]
    fn no_device_named_is_windows_default_with_its_name() {
        assert_eq!(
            outputs().label(""),
            "Windows Default (Headphones (Arctis Nova))"
        );
        assert_eq!(Devices::default().label(""), "Windows Default");
    }

    #[test]
    fn a_named_device_is_shown_by_name_and_says_when_it_is_gone() {
        let outputs = outputs();
        assert_eq!(outputs.label("speakers"), "Speakers (Realtek(R) Audio)");
        assert_eq!(
            outputs.label("monitor"),
            "LG ULTRAGEAR (NVIDIA High Definition Audio) (not connected)"
        );
        assert_eq!(outputs.label("gone"), "Unknown device (not connected)");
    }

    #[test]
    fn the_choices_are_the_default_then_what_can_be_used_now() {
        let outputs = outputs();
        let stored = |setting: &str| -> Vec<String> {
            outputs
                .choices(setting)
                .into_iter()
                .map(|(stored, _)| stored)
                .collect()
        };
        assert_eq!(stored(""), ["", "headset", "speakers"]);
        assert_eq!(stored("speakers"), ["", "headset", "speakers"]);
        assert_eq!(stored("monitor"), ["", "headset", "speakers", "monitor"]);
        assert_eq!(stored("gone"), ["", "headset", "speakers", "gone"]);
        assert_eq!(
            outputs.choices("gone").last().unwrap().1,
            "Unknown device (not connected)"
        );
    }

    #[test]
    #[ignore = "reads this PC's sound devices"]
    fn lists_the_devices() {
        for kind in [Kind::Output, Kind::Input] {
            let devices = devices(kind);
            println!("{kind:?}: {}", devices.label(""));
            for device in &devices.all {
                println!("  {} (connected: {})", device.name, device.connected);
            }
        }
    }
}
