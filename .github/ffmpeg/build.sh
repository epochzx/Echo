#!/usr/bin/env bash
# Builds the ffmpeg.exe Echo carries: FFmpeg with only what the viewer asks of it (Compress,
# crop, muting and Save audio), for 64-bit Windows 10 and 11, cross-compiled on Linux with
# mingw-w64. Every source is pinned to one commit or one file; a different one fails here.
#
#   build.sh <folder to build in> <folder for the result>
#
# The result: ffmpeg.exe, ffmpeg-LICENSE.txt, ffmpeg-SOURCE.txt and ffmpeg-size.txt.
#
# Needs: the posix-threads mingw-w64 gcc and g++ for x86_64, nasm, cmake before 4 at
# /usr/bin/cmake (x265 4.1 sets policies CMake 4 refuses), make, pkg-config, git, curl, zip.

set -euo pipefail

work=${1:?a folder to build in}
out=${2:?a folder for the result}
mkdir -p "$work" "$out"
work=$(realpath "$work")
out=$(realpath "$out")
here=$(dirname "$(realpath "$0")")

host=x86_64-w64-mingw32
cc=$host-gcc-posix
cxx=$host-g++-posix
cmake=/usr/bin/cmake
prefix=$work/prefix
jobs=$(nproc)

# Only what is built here is found, never a library of the machine's own.
export PKG_CONFIG_LIBDIR=$prefix/lib/pkgconfig
unset PKG_CONFIG_PATH

# --- The sources -----------------------------------------------------------------------

FFMPEG_URL=https://github.com/FFmpeg/FFmpeg.git
FFMPEG_TAG=n8.0.1
FFMPEG_COMMIT=894da5ca7d742e4429ffb2af534fcda0103ef593

# The Processor encoder for H.264. Its stable branch has no tags.
X264_URL=https://code.videolan.org/videolan/x264.git
X264_BRANCH=stable
X264_COMMIT=b35605ace3ddf7c1a5d67a2eb553f034aef41d55

# The Processor encoder for H.265.
X265_URL=https://bitbucket.org/multicoreware/x265_git.git
X265_TAG=4.1
X265_COMMIT=1d117bed4747758b51bd2c124d738527e30392cb

# NVIDIA's encoder. ⚠️ ffmpeg refuses a driver older than these headers, so they are the
# oldest that still have what the viewer passes (`-preset p7` came with 10.0): 11.1 needs
# driver 471.41, the last branch the GTX 600 and 700 series got. The newest (13.0) would
# need 570.0.
NVENC_URL=https://github.com/FFmpeg/nv-codec-headers.git
NVENC_TAG=n11.1.5.3
NVENC_COMMIT=43d91706e097565f57b311e567f0219838bcc2f6

# Intel's encoder: the library that finds the driver's own, the old one on older chips.
VPL_URL=https://github.com/intel/libvpl.git
VPL_TAG=v2.15.0
VPL_COMMIT=c45b5d786bf7cdabbe49ff1bab78693ad78feb78

# AMD's encoder: headers only.
AMF_URL=https://github.com/GPUOpen-LibrariesAndSDKs/AMF/releases/download/v1.5.0/AMF-headers-v1.5.0.tar.gz
AMF_SHA256=d569647fa26f289affe81a206259fa92f819d06db1e80cc334559953e82a3f01

# Clones `url` at `ref` (a tag, or a branch to look for the commit on) into `name`, and
# fails unless that is `commit`.
fetch() {
    local name=$1 url=$2 ref=$3 commit=$4 depth=${5:---depth=1}
    rm -rf "${work:?}/$name"
    git clone --quiet $depth --branch "$ref" "$url" "$work/$name"
    git -C "$work/$name" -c advice.detachedHead=false checkout --quiet "$commit"
    local got
    got=$(git -C "$work/$name" rev-parse HEAD)
    if [ "$got" != "$commit" ]; then
        echo "$name is at $got, not the pinned $commit" >&2
        exit 1
    fi
}

cd "$work"
fetch ffmpeg "$FFMPEG_URL" "$FFMPEG_TAG" "$FFMPEG_COMMIT"
# All of the branch: the pinned commit need not be its newest.
fetch x264 "$X264_URL" "$X264_BRANCH" "$X264_COMMIT" --no-single-branch
fetch x265 "$X265_URL" "$X265_TAG" "$X265_COMMIT"
fetch nvenc "$NVENC_URL" "$NVENC_TAG" "$NVENC_COMMIT"
fetch vpl "$VPL_URL" "$VPL_TAG" "$VPL_COMMIT"

curl --silent --show-error --fail --location "$AMF_URL" --output amf.tar.gz
if ! echo "$AMF_SHA256  amf.tar.gz" | sha256sum --check --status; then
    echo "The AMF headers are not the pinned file: $(sha256sum amf.tar.gz)" >&2
    exit 1
fi

# --- What ffmpeg is built from ---------------------------------------------------------

cat > "$work/toolchain.cmake" <<EOF
set(CMAKE_SYSTEM_NAME Windows)
set(CMAKE_SYSTEM_PROCESSOR x86_64)
set(CMAKE_C_COMPILER $cc)
set(CMAKE_CXX_COMPILER $cxx)
set(CMAKE_RC_COMPILER $host-windres)
set(CMAKE_FIND_ROOT_PATH /usr/$host $prefix)
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
EOF

# 8 bits a colour only, and no program of their own: the viewer asks for `yuv420p` or
# `nv12`, and only ffmpeg runs them.
cd "$work/x264"
CC=$cc ./configure --host=$host --cross-prefix=$host- --prefix="$prefix" \
    --enable-static --disable-cli --disable-opencl --bit-depth=8
make -j"$jobs"
make install

"$cmake" -S "$work/x265/source" -B "$work/x265-build" \
    -DCMAKE_TOOLCHAIN_FILE="$work/toolchain.cmake" -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$prefix" -DCMAKE_ASM_NASM_COMPILER=nasm \
    -DENABLE_SHARED=OFF -DENABLE_CLI=OFF -DHIGH_BIT_DEPTH=OFF
make -C "$work/x265-build" -j"$jobs"
make -C "$work/x265-build" install
# ⚠️ mingw's libgcc_s is the door to a DLL: named, ffmpeg.exe would need
# libgcc_s_seh-1.dll beside it.
sed -i 's/-lgcc_s//g' "$prefix/lib/pkgconfig/x265.pc"

make -C "$work/nvenc" PREFIX="$prefix" install

"$cmake" -S "$work/vpl" -B "$work/vpl-build" \
    -DCMAKE_TOOLCHAIN_FILE="$work/toolchain.cmake" -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$prefix" -DCMAKE_INSTALL_LIBDIR=lib \
    -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTS=OFF -DBUILD_EXAMPLES=OFF -DINSTALL_EXAMPLES=OFF \
    -DBUILD_EXPERIMENTAL=OFF
make -C "$work/vpl-build" -j"$jobs"
make -C "$work/vpl-build" install
# It is C++, which its own description leaves out for mingw: ffmpeg, linked as C, must be
# told of the C++ library.
sed -i 's/^Libs: .*/& -lstdc++ -lwinpthread/' "$prefix/lib/pkgconfig/vpl.pc"

# ffmpeg looks for `AMF/core/Version.h`.
mkdir -p "$work/amf"
tar -xzf "$work/amf.tar.gz" -C "$work/amf"
version=$(find "$work/amf" -path '*/core/Version.h' | head -n 1)
if [ -z "$version" ]; then
    echo "The AMF headers hold no core/Version.h" >&2
    exit 1
fi
rm -rf "$prefix/include/AMF"
cp -r "$(dirname "$(dirname "$version")")" "$prefix/include/AMF"

# --- ffmpeg ----------------------------------------------------------------------------

# Everything off, then what the viewer's calls need (crates/viewer/src/compress.rs,
# mutes.rs, trim.rs): a clip read and written as MP4, its picture decoded and encoded
# again by the Processor or a graphics card, cropped or its sample seconds joined; its
# sound copied, or mixed and encoded as AAC, into the clip or an .m4a.
# ⚠️ Direct3D 11 and 9 stay: Intel's encoder opens its session through Direct3D 11.
# Direct3D 12 is left out: Ubuntu's mingw-w64 headers lack what ffmpeg wants of it, and
# no encoder here is given a picture that way.
configure=(
    --enable-cross-compile --arch=x86_64 --target-os=mingw32
    --cross-prefix=$host- --cc=$cc --cxx=$cxx
    --pkg-config=pkg-config --pkg-config-flags=--static
    --disable-autodetect --disable-everything
    --disable-debug --disable-doc --disable-ffplay --disable-ffprobe
    --disable-network --disable-avdevice
    --enable-gpl
    --enable-libx264 --enable-libx265
    --enable-ffnvcodec --enable-nvenc --enable-amf --enable-libvpl
    --enable-d3d11va --enable-dxva2
    --enable-protocol=file,pipe
    --enable-demuxer=mov
    --enable-muxer=mp4,ipod
    --enable-decoder=h264,hevc,aac
    --enable-encoder=libx264,libx265,h264_nvenc,hevc_nvenc,h264_amf,hevc_amf,h264_qsv,hevc_qsv,aac
    --enable-parser=h264,hevc,aac
    --enable-bsf=aac_adtstoasc,extract_extradata,h264_mp4toannexb,hevc_mp4toannexb
    --enable-filter=crop,concat,scale,format,null,trim,amix,anullsrc,atrim,aresample,aformat,anull
)

cd "$work/ffmpeg"
# Everything linked in: no DLL of the compiler's goes beside it.
# ⚠️ No time of building written in, so two builds of these sources are the same file,
# byte for byte: the linker is told to leave it out and to drop the symbols itself, and
# `ffmpeg_g.exe` is what it wrote. `ffmpeg.exe` is that put through `strip`, which writes
# the time of day into it again.
export SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)
./configure --prefix="$prefix" "${configure[@]}" \
    --extra-cflags="-I$prefix/include" \
    --extra-ldflags="-L$prefix/lib -static -Wl,--no-insert-timestamp -Wl,-s" ||
    { tail -n 60 ffbuild/config.log >&2; exit 1; }
make -j"$jobs" ffmpeg_g.exe

cp ffmpeg_g.exe "$out/ffmpeg.exe"
cp COPYING.GPLv2 "$out/ffmpeg-LICENSE.txt"

# --- What it leans on ------------------------------------------------------------------

# ⚠️ Only Windows' own DLLs: anything else would have to ship beside it.
windows="advapi32 bcrypt cfgmgr32 crypt32 d3d11 d3d12 dxgi gdi32 kernel32 msvcrt ncrypt ole32 oleaut32 psapi secur32 setupapi shell32 shlwapi user32 version"
imports=$($host-objdump -p "$out/ffmpeg.exe" | sed -n 's/^[[:space:]]*DLL Name: //p' | tr 'A-Z' 'a-z' | sort -u)
for dll in $imports; do
    case " $windows " in
    *" ${dll%.dll} "*) ;;
    *)
        echo "ffmpeg.exe needs $dll, which is not one of Windows' own" >&2
        exit 1
        ;;
    esac
done

# --- What goes with it -----------------------------------------------------------------

cat > "$out/ffmpeg-SOURCE.txt" <<EOF
ffmpeg.exe is FFmpeg $FFMPEG_TAG, built for Echo with only the parts Echo uses, under the GNU
General Public License, version 2 or later (ffmpeg-LICENSE.txt). Echo runs it as a
separate program.

It was built from these sources, each at exactly this commit or file:

  FFmpeg             $FFMPEG_URL
                     $FFMPEG_TAG, commit $FFMPEG_COMMIT
  x264               $X264_URL
                     commit $X264_COMMIT
  x265               $X265_URL
                     $X265_TAG, commit $X265_COMMIT
  nv-codec-headers   $NVENC_URL
                     $NVENC_TAG, commit $NVENC_COMMIT
  libvpl             $VPL_URL
                     $VPL_TAG, commit $VPL_COMMIT
  AMF headers        $AMF_URL
                     SHA-256 $AMF_SHA256

by the script .github/ffmpeg/build.sh of ${GITHUB_SERVER_URL:-https://github.com}/${GITHUB_REPOSITORY:-epochzx/Echo}${GITHUB_SHA:+ at commit $GITHUB_SHA},
with $($cc --version | head -n 1), and FFmpeg configured with:

  $(printf '%s ' "${configure[@]}")
EOF

bytes=$(stat --format=%s "$out/ffmpeg.exe")
rm -f "$work/packed.zip"
(cd "$out" && zip --quiet -9 "$work/packed.zip" ffmpeg.exe)
packed=$(stat --format=%s "$work/packed.zip")
{
    echo "ffmpeg.exe  $bytes bytes ($(awk "BEGIN { printf \"%.2f\", $bytes / 1048576 }") MB)"
    echo "zipped      $packed bytes ($(awk "BEGIN { printf \"%.2f\", $packed / 1048576 }") MB)"
    echo "SHA-256     $(sha256sum "$out/ffmpeg.exe" | cut -d' ' -f1)"
    echo "needs       $(echo $imports)"
} | tee "$out/ffmpeg-size.txt"
