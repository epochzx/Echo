//! Which graphics card's video encoders there are: the recorder starts one, and the
//! settings grey out a codec the card cannot make.

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, MFCreateAttributes, MFMediaType_Video, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_REGISTER_TYPE_INFO, MFTEnum2, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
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

/// Whether the recorder's card can make the codec. Yes where that cannot be told, so a
/// codec is never taken away on a guess.
pub fn can_make(codec: Codec) -> bool {
    unsafe {
        // The calling thread may have no COM yet (a background thread) or its own kind
        // already (a window's thread, which is refused here and needs nothing).
        let entered = CoInitializeEx(None, COINIT_MULTITHREADED);
        let found = default_adapter()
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
    use super::*;

    /// This PC's card makes both, and a card that is not there is refused, not given
    /// this one's.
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
}
