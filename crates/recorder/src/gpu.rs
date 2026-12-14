//! The one Direct3D device every stage shares, in the three forms its users want: plain
//! for the converter, a device manager for Media Foundation, a WinRT wrapper for capture.

use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D9::IDirect3DDevice9;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
use windows::core::{Interface, Result};

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
    pub winrt: IDirect3DDevice,
    /// The graphics card the device is on. The encoder has to be that card's: on a PC
    /// with two, Windows lists both cards' encoders.
    pub adapter: LUID,
}

impl Gpu {
    pub fn new() -> Result<Self> {
        Self::on_adapter(None)
    }

    /// Creates the device on `adapter`, or Windows' default card when `None`. Desktop
    /// Duplication must run on the card that owns the display being recorded.
    pub fn on_adapter(adapter: Option<&IDXGIAdapter>) -> Result<Self> {
        let driver = if adapter.is_some() {
            // Direct3D rejects `HARDWARE` when a specific adapter is named.
            D3D_DRIVER_TYPE_UNKNOWN
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        };
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                adapter,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device.expect("D3D11CreateDevice succeeded without a device");
            let context = context.expect("D3D11CreateDevice succeeded without a context");

            // Capture callbacks, the converter and the encoder all drive this one context
            // from their own threads.
            let _ = context
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);

            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.expect("MFCreateDXGIDeviceManager succeeded without a manager");
            // The binding types this parameter as a Direct3D 9 device; the function takes
            // any device as IUnknown.
            let raw = device.as_raw();
            let as_unknown = IDirect3DDevice9::from_raw_borrowed(&raw)
                .expect("a live device has a non-null pointer");
            manager.ResetDevice(as_unknown, token)?;

            let dxgi: IDXGIDevice = device.cast()?;
            let winrt = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let adapter = dxgi.GetAdapter()?.GetDesc()?.AdapterLuid;

            Ok(Self {
                device,
                context,
                manager,
                winrt,
                adapter,
            })
        }
    }
}
