//! Generate synthetic cross-reader cases, including a real mixed-method pack.
//! The operator supplies a new private directory. Do not use fixture rights or
//! example time intervals as authorization for actual data.
use custom_compression::library::*;
use custom_compression::{
    CodecId as C, Digest, Engine, Identity, Options, Section, StreamOptions, TransformId as T,
};
use std::{
    fs::{self, File},
    io::Write,
    path::PathBuf,
};

fn report(name: &str, root: Digest) {
    print!("{name} ");
    for b in root {
        print!("{b:02x}");
    }
    println!();
}

fn fields() -> Vec<(T, Vec<u8>)> {
    let mut fields = Vec::new();
    for key in 1..=8 {
        let width = match key {
            1 | 4 => 2,
            2 | 5 | 7 => 4,
            _ => 8,
        };
        let mut column = Vec::new();
        for i in 0..1031u64 {
            let value = match i % 517 {
                0 => u64::MAX,
                13 => 1 << 63,
                52 => 7,
                _ => i * i + 25,
            };
            column.extend_from_slice(&value.to_le_bytes()[..width]);
        }
        fields.push((T(key), column));
    }
    let mut numeric = Vec::new();
    let mut optional = Vec::new();
    for x in [
        0.,
        -0.,
        1.,
        247.,
        -1234.,
        -100000.,
        1.25,
        0.000345,
        f64::INFINITY,
        f64::from_bits(0x7ff8000000004321),
    ] {
        numeric.extend_from_slice(&x.to_le_bytes());
        optional.extend_from_slice(&[0, 1, 2]);
        optional.extend_from_slice(&x.to_le_bytes());
    }
    fields.push((T::DECIMAL_TEXT, b"002874.500,12,-7,\xff;".repeat(503)));
    fields.push((T::EXACT64, numeric));
    fields.push((T::PRESENT64, optional));
    fields.push((T::NONE, b"abc".repeat(152001)));
    fields
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("expected a new output directory")?,
    );
    fs::create_dir(&dir)?;
    let save = |name: &str, data: &[u8]| File::create_new(dir.join(name))?.write_all(data);
    let mut engine = Engine::default();
    let samples: Vec<_> = (0..800)
        .map(|i| {
            format!(
                "component {i:06},warehouse {},count {},weight {:08}.000",
                i % 7,
                i % 77,
                500 + i
            )
        })
        .collect();
    let refs: Vec<_> = samples.iter().map(String::as_bytes).collect();
    let trained = engine.train_dictionary(&refs, 2048)?;
    let raw = b"warehouse 2,count 14,weight,component,location A".repeat(32);
    save("trained.dict", &trained)?;
    save("raw.dict", &raw)?;
    let dicts = [
        engine.add_dictionary(&trained)?,
        engine.add_dictionary(&raw)?,
    ];
    let mut writer = engine.segment_writer(File::create_new(dir.join("combined.ccs"))?)?;
    let fields = fields();
    let plan: Vec<_> = fields
        .iter()
        .map(|(key, body)| Section::new(body.len(), *key))
        .collect();
    let all: Vec<_> = fields.iter().flat_map(|(_, v)| v.iter().copied()).collect();
    let mut original = Vec::new();
    for codec in [C::STORE, C::ZSTD, C::LZ4] {
        let opts = Options::require(codec);
        for (key, body) in &fields {
            writer.push(body, opts.with_transform(*key))?;
            original.extend_from_slice(body);
        }
        writer.push_sections(&all, &plan, opts)?;
        original.extend_from_slice(&all);
    }
    for dict in dicts {
        let data = samples[10..100].join("\n");
        writer.push(
            data.as_bytes(),
            Options::require(C::ZSTD).with_dictionary(dict),
        )?;
        original.extend_from_slice(data.as_bytes());
    }
    let receipt = writer.finish()?;
    report("combined.ccs", receipt.root);
    save("combined.bin", &original)?;
    let rev = Revision {
        scope: Scope(18),
        item: 42,
        version: 5,
    };
    let mut lib = Library::new(engine, FileStore::open(dir.join("store"))?);
    let produce =
        |r, a| r == rev && matches!(a, Access::Retain | Access::Prepare | Access::Original);
    let settings = Retention {
        encoding: Options::require(C::ZSTD).with_dictionary(dicts[0]),
        expected: Some(receipt.original),
        ..Default::default()
    };
    let source = lib.retain(rev, &original[..], settings, &produce)?.pin;
    let spec = ViewSpec::new(ViewKind::TEXT, Fidelity::Derived, b"header", b"demo-1");
    let mut visible = b"Sample: ".to_vec();
    visible.extend_from_slice(&original[..879]);
    let slices = [Piece::Literal(&visible[..8]), Piece::Source(0..879)];
    let page = lib
        .prepare_view(source, spec, Identity::of(&visible), &slices, &produce)?
        .pin;
    for (name, selection) in [
        ("original.pin", Selection::Original(source)),
        ("view.pin", Selection::View(page)),
    ] {
        let record = selection.to_bytes();
        save(name, &record)?;
        report(name, custom_compression::digest(&record));
    }
    save("view.bin", &visible)?;
    let mut file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dir.join("revision.ccl"))?;
    let compact = lib
        .reader(source, &|r, a| {
            produce(r, a) || (r == rev && a == Access::View(page.recipe))
        })
        .stage_compact(&mut file, &[page], CompactLimits::default())?;
    file.sync_all()?;
    report("revision.ccl", compact.binding.directory);
    save(
        "plain.ccb",
        &Engine::default().encode(&visible, Options::require(C::ZSTD))?,
    )?;
    // Test clock and rights for these synthetic bytes only.
    let job = Job {
        scope: rev.scope,
        id: 9,
        issued: 1577836800,
        expires: 4102444800,
        generation: 13,
    };
    let current = |j| {
        (j == job).then_some(Current {
            generation: job.generation,
            now: 1750000000,
        })
    };
    let rights = |r, a| {
        r == rev
            && (a == Access::Original
                || a == Access::View(page.recipe)
                || a == Access::OfflineOriginal { job: 9 }
                || a == Access::OfflineView {
                    job: 9,
                    recipe: page.recipe,
                })
    };
    let gate = JobGate {
        current: &current,
        authorize: &rights,
    };
    let select = [Selection::View(page), Selection::Original(source)];
    for (name, key) in [
        ("raw.ccp", C::STORE),
        ("zstd.ccp", C::ZSTD),
        ("lz4.ccp", C::LZ4),
    ] {
        let mut staged = Vec::new();
        let policy = StreamOptions {
            block_size: 65536,
            encoding: Options::require(key),
        };
        let r = lib.export_to_staging(job, &select, policy, gate, &mut staged)?;
        save(name, &staged)?;
        report(name, r.root);
    }
    Ok(())
}
