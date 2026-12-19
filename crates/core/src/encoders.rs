use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, MF_VERSION, MFCreateAttributes, MFMediaType_Video, MFSTARTUP_NOSOCKET, MFShutdown,
    MFStartup, MFT_CATEGORY_VIDEO_DECODER, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO, MFTEnum2,
    MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, Result};

use crate::config::Codec;

pub fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::H265 => MFVideoFormat_HEVC,
    }
}

// nv12 hardware encoders pinned to adapter luid so multi-gpu systems match textures
pub fn hardware(codec: Codec, adapter: LUID) -> Result<Vec<IMFActivate>> {
    unsafe {
        let mut on = None;
        MFCreateAttributes(&mut on, 1)?;
        let on = on.expect("MFCreateAttributes succeeded without attributes");
        on.SetBlob(
            &MFT_ENUM_ADAPTER_LUID,
            std::slice::from_raw_parts(
                (&raw const adapter).cast::<u8>(),
                std::mem::size_of::<LUID>(),
            ),
        )?;
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype(codec),
        };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &on,
            &mut list,
            &mut count,
        )?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let taken = std::slice::from_raw_parts_mut(list, count as usize)
            .iter_mut()
            .filter_map(Option::take)
            .collect();
        CoTaskMemFree(Some(list as _));
        Ok(taken)
    }
}

pub fn default_adapter() -> Result<LUID> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        Ok(factory.EnumAdapters1(0)?.GetDesc1()?.AdapterLuid)
    }
}

fn decoders_for(format: GUID) -> Result<Vec<IMFActivate>> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: format,
        };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_ASYNCMFT
                | MFT_ENUM_FLAG_HARDWARE
                | MFT_ENUM_FLAG_LOCALMFT
                | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut list,
            &mut count,
        )?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let taken = std::slice::from_raw_parts_mut(list, count as usize)
            .iter_mut()
            .filter_map(Option::take)
            .collect();
        CoTaskMemFree(Some(list as _));
        Ok(taken)
    }
}

// defaults true on query failure
pub fn can_decode(codec: Codec) -> bool {
    unsafe {
        let entered = CoInitializeEx(None, COINIT_MULTITHREADED);
        let started = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
        let found = decoders_for(subtype(codec)).map_or(true, |list| !list.is_empty());
        if started.is_ok() {
            let _ = MFShutdown();
        }
        if entered.is_ok() {
            CoUninitialize();
        }
        found
    }
}

// true when adapter 0 is software fallback
fn stands_in() -> Result<bool> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let flags = factory.EnumAdapters1(0)?.GetDesc1()?.Flags;
        Ok(flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0)
    }
}

// defaults true on query failure or software adapter
pub fn can_make(codec: Codec) -> bool {
    unsafe {
        // com may already be initialized with another apartment model
        let entered = CoInitializeEx(None, COINIT_MULTITHREADED);
        let found = stands_in().unwrap_or(true)
            || default_adapter()
                .and_then(|adapter| hardware(codec, adapter))
                .map_or(true, |encoders| !encoders.is_empty());
        if entered.is_ok() {
            CoUninitialize();
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute;
    use windows::core::PWSTR;

    use super::*;

    fn friendly_name(activate: &IMFActivate) -> String {
        unsafe {
            let mut text = PWSTR::null();
            let mut length = 0;
            match activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut length)
            {
                Ok(()) => {
                    let name = text.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(text.0 as _));
                    name
                }
                Err(_) => "unnamed".to_owned(),
            }
        }
    }

    #[test]
    #[ignore = "asks the graphics card's driver for its encoders"]
    fn the_card_here_makes_both_codecs() {
        let card = default_adapter().unwrap();
        for codec in [Codec::H265, Codec::H264] {
            assert!(!hardware(codec, card).unwrap().is_empty(), "{codec}");
            assert!(can_make(codec));
        }
        let none = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        assert!(hardware(Codec::H264, none).is_err());
    }

    #[test]
    #[ignore = "asks Windows for its installed video decoders"]
    fn windows_here_decodes_both_codecs() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).unwrap();
        }
        for codec in [Codec::H265, Codec::H264] {
            let list = decoders_for(subtype(codec)).unwrap();
            let names: Vec<_> = list.iter().map(friendly_name).collect();
            println!("{codec} decoders: {names:?}");
            assert!(!list.is_empty(), "{codec}");
            assert!(can_decode(codec));
        }
        let bogus = GUID::from_u128(0xdead_beef_cafe_babe_0123_4567_89ab_cdef);
        assert!(decoders_for(bogus).unwrap().is_empty());
        unsafe {
            let _ = MFShutdown();
        }
    }
}
