#!/usr/bin/env bash
set -euo pipefail

# Builds the pinned MikageArt3m1s runtime (Artemis, Rust) as
# ArtemisRuntime.xcframework: one dynamic framework per SDK holding the
# mikage-artemis cdylib. It needs a Rust toolchain with the iOS targets
# (rustup target add aarch64-apple-ios aarch64-apple-ios-sim), and cmake and
# python3 (ninja too if present) because shaderc is built from source. The
# runtime draws with Metal, the app pulls its sound, and movies are decoded
# by the shared FFmpeg.xcframework, so build that first
# (scripts/build-ffmpeg-ios.sh).

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
SOURCE_DIR="${PROJECT_DIR}/Engine/ArtemisRuntime/Source"
HEADER="${SOURCE_DIR}/crates/mikage-artemis/include/mikage_artemis.h"
BUILD_ROOT="${PROJECT_DIR}/build/artemis"
OUTPUT="${PROJECT_DIR}/build/ArtemisRuntime.xcframework"
DEPLOYMENT_TARGET="15.0"
CRATE="mikage-artemis"
LIBRARY="mikage_artemis"
FRAMEWORK_NAME="ArtemisRuntime"

if [[ -e "${OUTPUT}" ]]; then
    echo "${OUTPUT} already exists; remove the generated build directory before rebuilding." >&2
    exit 1
fi

if [[ ! -f "${SOURCE_DIR}/Cargo.toml" || ! -f "${HEADER}" ]]; then
    echo "MikageArt3m1s source submodule is missing. Run: git submodule update --init Engine/ArtemisRuntime/Source" >&2
    exit 1
fi

for tool in cargo cmake python3; do
    command -v "${tool}" >/dev/null 2>&1 || { echo "${tool} not found; it is needed to build ${CRATE}." >&2; exit 1; }
done

# The shared FFmpeg.xcframework that the app embeds once for every engine.
FFMPEG_XCFRAMEWORK="${PROJECT_DIR}/build/FFmpeg.xcframework"
if [[ ! -f "${FFMPEG_XCFRAMEWORK}/ios-arm64/FFmpeg.framework/FFmpeg" || ! -f "${FFMPEG_XCFRAMEWORK}/ios-arm64-simulator/FFmpeg.framework/FFmpeg" ]]; then
    echo "Shared FFmpeg is missing. Run: bash scripts/build-ffmpeg-ios.sh" >&2
    exit 1
fi

export IPHONEOS_DEPLOYMENT_TARGET="${DEPLOYMENT_TARGET}"
export CARGO_TARGET_DIR="${BUILD_ROOT}/target"
# One codegen unit with thin LTO makes the framework noticeably smaller.
export CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1

build_slice() {
    local target="$1"
    local slice="$2"
    local sdk="$3"
    local clang_target="$4"
    echo "Building ${CRATE} for ${target}"
    local sdk_path
    sdk_path="$(xcrun --sdk "${sdk}" --show-sdk-path)"

    # ffmpeg-sys-next takes a prebuilt FFmpeg as FFMPEG_DIR/include and
    # FFMPEG_DIR/lib. Every library it asks for is the one shared framework
    # binary, whose install name is @rpath/FFmpeg.framework/FFmpeg.
    local ffmpeg_framework="${FFMPEG_XCFRAMEWORK}/${slice}/FFmpeg.framework"
    local ffmpeg_dir="${BUILD_ROOT}/${slice}/ffmpeg"
    rm -rf "${ffmpeg_dir}"
    mkdir -p "${ffmpeg_dir}/lib"
    ln -s "${ffmpeg_framework}/Headers" "${ffmpeg_dir}/include"
    local name
    for name in avcodec avformat avutil swscale swresample; do
        ln -s "${ffmpeg_framework}/FFmpeg" "${ffmpeg_dir}/lib/lib${name}.dylib"
    done

    # bindgen reads the FFmpeg headers for the iOS SDK. SDKROOT stays unset:
    # ffmpeg-sys-next also compiles and runs a probe program on the host,
    # and rustc, cc and cmake find the iOS SDK themselves.
    local bindgen_var="BINDGEN_EXTRA_CLANG_ARGS_${target//-/_}"

    # Only the dynamic library: its exports are the C API.
    env FFMPEG_DIR="${ffmpeg_dir}" \
        "${bindgen_var}=--target=${clang_target} -isysroot '${sdk_path}'" \
        cargo rustc --manifest-path "${SOURCE_DIR}/Cargo.toml" \
            -p "${CRATE}" --lib --release --locked \
            --target "${target}" --crate-type cdylib

    local dylib="${CARGO_TARGET_DIR}/${target}/release/lib${LIBRARY}.dylib"
    if [[ ! -f "${dylib}" ]]; then
        echo "cargo did not produce ${dylib}." >&2
        exit 1
    fi

    local framework="${BUILD_ROOT}/${slice}/${FRAMEWORK_NAME}.framework"
    rm -rf "${framework}"
    mkdir -p "${framework}/Headers" "${framework}/Modules"
    cp "${dylib}" "${framework}/${FRAMEWORK_NAME}"
    install_name_tool -id "@rpath/${FRAMEWORK_NAME}.framework/${FRAMEWORK_NAME}" "${framework}/${FRAMEWORK_NAME}"
    cp "${HEADER}" "${framework}/Headers/"
    cat > "${framework}/Headers/${FRAMEWORK_NAME}.h" <<'EOT'
#include "mikage_artemis.h"
EOT
    cat > "${framework}/Modules/module.modulemap" <<EOT
framework module ${FRAMEWORK_NAME} {
    umbrella header "${FRAMEWORK_NAME}.h"
    export *
}
EOT
    local platform="iPhoneOS"
    [[ "${sdk}" == "iphonesimulator" ]] && platform="iPhoneSimulator"
    cat > "${framework}/Info.plist" <<EOT
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleExecutable</key><string>${FRAMEWORK_NAME}</string>
    <key>CFBundleIdentifier</key><string>moe.cheney233.mikage.ArtemisRuntime</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>${FRAMEWORK_NAME}</string>
    <key>CFBundlePackageType</key><string>FMWK</string>
    <key>CFBundleShortVersionString</key><string>1.0</string>
    <key>CFBundleVersion</key><string>1</string>
    <key>CFBundleSupportedPlatforms</key><array><string>${platform}</string></array>
    <key>MinimumOSVersion</key><string>${DEPLOYMENT_TARGET}</string>
</dict>
</plist>
EOT

    local binary="${framework}/${FRAMEWORK_NAME}"
    for symbol in artemis_abi_version artemis_last_error artemis_set_log_callback artemis_register_font \
        artemis_clear_fonts artemis_open artemis_platform artemis_screen_size artemis_set_surface \
        artemis_detach_surface artemis_step artemis_pointer artemis_touch artemis_wheel artemis_key \
        artemis_set_focused artemis_run_command artemis_controls artemis_next_event artemis_answer_dialog \
        artemis_capture artemis_audio artemis_audio_sample_rate artemis_audio_render artemis_audio_release \
        artemis_close; do
        if ! nm -gU "${binary}" | grep " _${symbol}$" >/dev/null; then
            echo "${binary} does not export ${symbol}." >&2
            exit 1
        fi
    done
    # FFmpeg comes from the shared framework, not a copy of its own.
    if ! otool -L "${binary}" | grep "@rpath/FFmpeg.framework/FFmpeg" >/dev/null; then
        echo "${binary} does not link the shared FFmpeg.framework." >&2
        exit 1
    fi
    if nm -U "${binary}" | grep -E " _avcodec_(open2|send_packet)$" >/dev/null; then
        echo "${binary} still contains its own FFmpeg." >&2
        exit 1
    fi
}

build_slice aarch64-apple-ios ios-arm64 iphoneos "arm64-apple-ios${DEPLOYMENT_TARGET}"
build_slice aarch64-apple-ios-sim ios-arm64-simulator iphonesimulator "arm64-apple-ios${DEPLOYMENT_TARGET}-simulator"

# Drop local symbols: they only take space in the app (several MB per
# framework). Exported symbols, which the app and dyld use, stay.
for framework in "${BUILD_ROOT}/ios-arm64/${FRAMEWORK_NAME}.framework" "${BUILD_ROOT}/ios-arm64-simulator/${FRAMEWORK_NAME}.framework"; do
    strip -x "${framework}/$(basename "${framework}" .framework)"
done

xcodebuild -create-xcframework \
    -framework "${BUILD_ROOT}/ios-arm64/${FRAMEWORK_NAME}.framework" \
    -framework "${BUILD_ROOT}/ios-arm64-simulator/${FRAMEWORK_NAME}.framework" \
    -output "${OUTPUT}"

test -f "${OUTPUT}/Info.plist"
echo "Created ${OUTPUT}"
