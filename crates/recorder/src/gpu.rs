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
    // adapter luid for matching hardware encoder
    pub adapter: LUID,
}

impl Gpu {
    pub fn new() -> Result<Self> {
        Self::on_adapter(None)
    }

    // desktop duplication requires device on monitor adapter
    pub fn on_adapter(adapter: Option<&IDXGIAdapter>) -> Result<Self> {
        let driver = if adapter.is_some() {
            // d3d11 rejects hardware driver type with explicit adapter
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

            // capture, convert, and encode share context across threads
            let _ = context
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);

            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.expect("MFCreateDXGIDeviceManager succeeded without a manager");
            // binding types param as d3d9 device, accepts any iunknown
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
