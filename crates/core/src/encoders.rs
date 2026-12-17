//! Which graphics card video encoders and Windows video decoders are installed: the
//! recorder starts an encoder (falling back to H.264 when H.265 cannot be encoded or
//! decoded), and the settings grey out a codec this PC cannot record and play.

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

/// The media subtype a codec's compressed frames are.
pub fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::H265 => MFVideoFormat_HEVC,
    }
}

/// The hardware encoders on the graphics card `adapter` that turn NV12 into the codec,
/// best first. Another card's encoder cannot take this card's textures, and on a PC with
/// two cards Windows lists both cards' encoders.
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

/// The card a device is made on when none is named, as the recorder makes its own: the
/// first Windows lists.
pub fn default_adapter() -> Result<LUID> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        Ok(factory.EnumAdapters1(0)?.GetDesc1()?.AdapterLuid)
    }
}

/// The video decoders installed in Windows (built-in, hardware, or Store extensions such
/// as Microsoft's HEVC Video Extensions) that accept `format`.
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

/// Whether Windows has a Media Foundation decoder installed for `codec` (for H.265,
/// Microsoft's HEVC Video Extensions or a vendor decoder). Yes where that cannot be told,
/// so a codec is never taken away on a guess.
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

/// Whether the first card Windows lists is only its own software one, which stands in for
/// the real card while that card's driver is away.
fn stands_in() -> Result<bool> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let flags = factory.EnumAdapters1(0)?.GetDesc1()?.Flags;
        Ok(flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0)
    }
}

/// Whether the recorder's card can make the codec. Yes where that cannot be told, so a
/// codec is never taken away on a guess.
pub fn can_make(codec: Codec) -> bool {
    unsafe {
        // The calling thread may have no COM yet (a background thread) or its own kind
        // already (a window's thread, which is refused here and needs nothing).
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

    /// A card that encodes both codecs is found to, and a card that is not there is
    /// refused, not given the default one's encoders.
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

    /// Windows with both decoders installed decodes H.264 and H.265, and reports no decoder
    /// for an unknown format.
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
