#![cfg(feature = "recovery")]
use compression_formats::{
    FormatLimits,
    audio::{FLAC, Flac, PCM_DELTA, Pcm, PcmDelta},
    drawing::{FACETS, FacetDelta},
    images::{ExactJpeg, JPEG},
};
use custom_compression::{CodecId, Engine, Identity, Options, library::*};
use std::{fs, process::Command};

#[test]
fn authorized_file_restore_in_a_fresh_process_supports_the_four_site_methods() {
    let limits = FormatLimits::default();
    let mut engine = Engine::default();
    let pcm = Pcm {
        channels: 1,
        bits: 16,
        rate: 44100,
    };
    engine.register_codec(JPEG, ExactJpeg::new(limits)).unwrap();
    engine
        .register_codec(FLAC, Flac::new(pcm, limits).unwrap())
        .unwrap();
    engine
        .register_transform(PCM_DELTA, PcmDelta::new(pcm).unwrap())
        .unwrap();
    engine.register_transform(FACETS, FacetDelta).unwrap();
    let sound: Vec<u8> = (0..8192i16).flat_map(|v| (v % 47).to_le_bytes()).collect();
    let data = [
        include_bytes!("../vectors/rotated.jpg").to_vec(),
        sound.clone(),
        sound,
        vec![17; 50 * 54],
    ];
    let choices = [
        Options::require(JPEG),
        Options::require(FLAC),
        Options::require(CodecId::LZ4).with_transform(PCM_DELTA),
        Options::require(CodecId::ZSTD).with_transform(FACETS),
    ];
    let mut original = Vec::new();
    let mut ends = Vec::new();
    for field in data {
        original.extend_from_slice(&field);
        ends.push(original.len() as u64);
    }
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("backup");
    let mut lib = Library::new(engine, FileStore::open(&store).unwrap());
    let r = Revision {
        scope: Scope(2),
        item: 7,
        version: 4,
    };
    let options = Retention {
        boundary: Boundary::Ends(&ends),
        expected: Some(Identity::of(&original)),
        ..Default::default()
    };
    let pin = lib
        .retain_with(r, &original[..], options, &|_, _| true, |p| {
            Ok(choices[p.index as usize])
        })
        .unwrap()
        .pin;
    drop(lib);
    let record = Selection::Original(pin).to_bytes();
    let path = dir.path().join("approved.pin");
    fs::write(&path, &record).unwrap();
    let expected = custom_compression::digest(&record)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let out = dir.path().join("recovered");
    let result = Command::new(env!("CARGO_BIN_EXE_ccpack-formats"))
        .arg("restore")
        .arg(&store)
        .arg(path)
        .arg(&out)
        .args(["--pin-sha256", &expected])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(out).unwrap(), original);
}

#[test]
fn format_command_unpacks_mixed_dictionary_and_site_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut engine = Engine::default();
    engine
        .register_codec(JPEG, ExactJpeg::new(FormatLimits::default()))
        .unwrap();
    let mut keys = Vec::new();
    for name in ["left", "right"] {
        let dictionary = name.as_bytes().repeat(200);
        fs::write(dir.join(name), &dictionary).unwrap();
        keys.push(engine.add_dictionary(&dictionary).unwrap());
    }
    let path = dir.join("mixed.ccs");
    let mut writer = engine
        .segment_writer(fs::File::create_new(&path).unwrap())
        .unwrap();
    let mut original = Vec::new();
    for id in keys {
        let bytes = b"one archive with two required dictionaries";
        writer
            .push(bytes, Options::require(CodecId::ZSTD).with_dictionary(id))
            .unwrap();
        original.extend_from_slice(bytes);
    }
    let picture = include_bytes!("../vectors/progressive.jpg");
    original.extend_from_slice(picture);
    writer.push(picture, Options::require(JPEG)).unwrap();
    writer.finish().unwrap();
    let expected = custom_compression::digest(&original)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let output = dir.join("result");
    let result = Command::new(env!("CARGO_BIN_EXE_ccpack-formats"))
        .arg("unpack")
        .arg(path)
        .arg(&output)
        .args(["--expect", &expected, "--dictionary"])
        .arg(dir.join("left"))
        .arg("--dictionary")
        .arg(dir.join("right"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(output).unwrap(), original);
}
