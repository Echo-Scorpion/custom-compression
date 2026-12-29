//! Export only what the selected readers actually emitted. Rechunk across
//! source boundaries, never across entries. Even short views are self-contained.
use super::{
    Job, JobEntry, JobGate, JobReceipt, Selection,
    layout::{FOOTER, MAGIC},
    plan::{Input, JobItem, Plan, require_frame_room, validate},
};
use crate::library::{Library, Session, Store, manifest::Part};
use crate::{
    CodecId, Digest, Engine, Error, Identity, Method, Options, Result, StreamOptions,
    block::BlockInput, control::write_all, digest,
};
use std::{collections::HashMap, io::Write};

// Dictionary and transform dependencies have been excluded by preflight.
#[derive(Clone, Copy, PartialEq, Eq)]
struct EncodingKey(Method, i32);

impl From<Options> for EncodingKey {
    fn from(options: Options) -> Self {
        Self(options.method, options.level)
    }
}

#[derive(Clone, Copy)]
struct LastEncoding {
    key: EncodingKey,
    ordinal: u32,
    // All representations so far required the same codec, if known.
    only_required: Option<CodecId>,
}
impl LastEncoding {
    fn allows_match(self, next: EncodingKey) -> bool {
        !matches!((self.only_required,next.0),(Some(first),Method::Require(second)) if first!=second)
    }
    fn updated(prior: Option<Self>, key: EncodingKey, ordinal: u32) -> Self {
        let only_required = match key.0 {
            Method::Require(id) if prior.is_none_or(|last| last.only_required == Some(id)) => {
                Some(id)
            }
            _ => None,
        };
        Self {
            key,
            ordinal,
            only_required,
        }
    }
}

struct Export<'a, W> {
    engine: &'a Engine,
    gate: JobGate<'a>,
    receipt: JobReceipt,
    index: Vec<u8>,
    catalog: Vec<u8>,
    seen: HashMap<Identity, LastEncoding>,
    // Only needed if one input may be encoded under different settings.
    frames: Option<HashMap<Digest, u32>>,
    out: W,
}

impl JobGate<'_> {
    fn exporting(self, engine: &Engine, job: Job, entry: JobEntry) -> Result<()> {
        self.check(engine, job, entry)?;
        if !(self.authorize)(entry.revision, entry.online()) {
            return Err(Error::Denied);
        }
        self.live(engine, job)
    }
}

impl<S: Store> Library<S> {
    /// Write a deterministic pack for the selected outputs using built-in codecs.
    /// Supply a fresh private sink and discard it on every error. Store the receipt
    /// separately and recheck the job before publishing staged bytes.
    pub fn export_to_staging(
        &self,
        job: Job,
        list: &[Selection],
        options: StreamOptions,
        gate: JobGate<'_>,
        out: impl Write,
    ) -> Result<JobReceipt> {
        let inputs = list.iter().map(|selection| Input {
            selection,
            options: &options,
            ends: None,
        });
        self.export_inputs(job, inputs, gate, out)
    }

    /// Export exactly the selected outputs with per-entry settings.
    /// Use a fresh private sink and discard it on any error, just as for
    /// [`Library::export_to_staging`].
    pub fn export_plan_to_staging(
        &self,
        job: Job,
        list: &[JobItem<'_>],
        gate: JobGate<'_>,
        out: impl Write,
    ) -> Result<JobReceipt> {
        let inputs = list.iter().map(JobItem::input);
        self.export_inputs(job, inputs, gate, out)
    }

    fn export_inputs<'a>(
        &self,
        job: Job,
        inputs: impl ExactSizeIterator<Item = Input<'a>>,
        gate: JobGate<'_>,
        mut out: impl Write,
    ) -> Result<JobReceipt> {
        let engine = &self.engine;
        let Plan {
            sorted,
            receipt,
            capacity,
        } = validate(engine, job, inputs)?;
        let check_all = || {
            for s in &sorted {
                gate.exporting(engine, job, s.input.selection.entry())?;
            }
            Ok(())
        };
        check_all()?;
        let mut catalog = Vec::new();
        catalog
            .try_reserve_exact(receipt.index_size(engine.limits())?)
            .map_err(|_| Error::Allocation)?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(capacity)
            .map_err(|_| Error::Allocation)?;
        write_all(&mut out, MAGIC, || gate.live(engine, job))?;
        let mixed = sorted.windows(2).any(|pair| {
            let a = pair[0].input.options.encoding;
            let b = pair[1].input.options.encoding;
            EncodingKey::from(a) != EncodingKey::from(b)
        });
        let mut writer = Export {
            engine,
            gate,
            receipt,
            index: Vec::new(),
            catalog,
            seen: HashMap::new(),
            frames: mixed.then(HashMap::new),
            out,
        };
        let mut view_work = engine.limits().max_read_work;
        for planned in &sorted {
            let selection = planned.input.selection;
            let options = *planned.input.options;
            let entry = selection.entry();
            let can_read = |r, a| {
                r == entry.revision
                    && a == entry.online()
                    && gate.exporting(engine, job, entry).is_ok()
            };
            let reader = self.reader(selection.source(), &can_read);
            entry.write(&mut writer.catalog, planned.count);
            let budget = if entry.view.is_some() {
                view_work
            } else {
                entry.output.len
            };
            let mut lengths = planned.lengths();
            let mut remaining = lengths.next();
            let (stats, _) = reader.visit(
                selection.view(),
                &mut Session::default(),
                budget,
                |_, mut bytes, _| {
                    while !bytes.is_empty() {
                        let target = remaining.ok_or(Error::Integrity)?;
                        let (head, tail) = bytes.split_at(bytes.len().min(target - buf.len()));
                        buf.extend_from_slice(head);
                        if buf.len() == target {
                            writer.chunk(entry, options, &buf)?;
                            buf.clear();
                            remaining = lengths.next();
                        }
                        bytes = tail;
                    }
                    Ok(())
                },
            )?;
            if entry.view.is_some() {
                view_work -= stats.decoded_bytes;
            }
            if remaining.is_some() || !buf.is_empty() {
                return Err(Error::Integrity);
            }
        }
        writer.finish(check_all)
    }
}

impl<W: Write> Export<'_, W> {
    fn chunk(&mut self, entry: JobEntry, options: StreamOptions, bytes: &[u8]) -> Result<()> {
        let job = self.receipt.job;
        let check = || self.gate.exporting(self.engine, job, entry);
        check()?;
        let mut input = BlockInput::new(bytes);
        let identity = input.identify();
        input.check_time(self.engine)?;
        let prior = self.seen.get(&identity).copied();
        let encoding = options.encoding;
        let key = EncodingKey::from(encoding);
        let ordinal = if let Some(saved) = prior.filter(|p| p.key == key) {
            saved.ordinal
        } else {
            // A first appearance needs space in both tables. Trial scratch
            // is bounded independently. Some codecs need a larger temporary
            // destination than the final frame or its plain fallback.
            if !prior.is_some_and(|p| p.allows_match(key)) {
                let next = JobReceipt {
                    blocks: self
                        .receipt
                        .blocks
                        .checked_add(1)
                        .ok_or(Error::Limit("job blocks"))?,
                    ..self.receipt
                };
                require_frame_room(next, self.engine, bytes.len(), options)?;
            }
            let frame = self.engine.encode_input(
                input,
                encoding,
                self.engine.limits().max_encoded_block,
            )?;
            let hash = digest(&frame);
            check()?;
            let ordinal =
                if let Some(&ordinal) = self.frames.as_ref().and_then(|frames| frames.get(&hash)) {
                    ordinal
                } else {
                    self.store(entry, bytes.len(), hash, &frame)?
                };
            self.seen.try_reserve(1).map_err(|_| Error::Allocation)?;
            self.seen
                .insert(identity, LastEncoding::updated(prior, key, ordinal));
            ordinal
        };
        self.catalog.extend_from_slice(&ordinal.to_le_bytes());
        Ok(())
    }
    fn store(&mut self, entry: JobEntry, len: usize, hash: Digest, frame: &[u8]) -> Result<u32> {
        let ordinal = self.receipt.blocks;
        self.receipt.blocks = ordinal.checked_add(1).ok_or(Error::Limit("job blocks"))?;
        let stored = u32::try_from(frame.len()).map_err(|_| Error::Limit("job block"))?;
        let limits = self.engine.limits();
        let overhead = self.receipt.index_size(limits)? as u64 + FOOTER as u64;
        self.receipt.stored_len = self
            .receipt
            .stored_len
            .checked_add(stored.into())
            .filter(|&n| n <= limits.max_stored_bytes - overhead)
            .ok_or(Error::Limit("job bytes"))?;
        let part = Part {
            stored,
            len: len as u32,
            hash,
            start: 0,
        };
        self.index
            .try_reserve(crate::library::manifest::ENTRY)
            .map_err(|_| Error::Allocation)?;
        part.write(&mut self.index);
        write_all(&mut self.out, frame, || {
            self.gate.exporting(self.engine, self.receipt.job, entry)
        })?;
        if let Some(frames) = &mut self.frames {
            frames.try_reserve(1).map_err(|_| Error::Allocation)?;
            frames.insert(hash, ordinal);
        }
        Ok(ordinal)
    }
    fn finish(mut self, check: impl Fn() -> Result<()>) -> Result<JobReceipt> {
        check()?;
        let size = self.receipt.index_size(self.engine.limits())?;
        self.index
            .try_reserve_exact(self.catalog.len())
            .map_err(|_| Error::Allocation)?;
        self.index.extend_from_slice(&self.catalog);
        if self.index.len() != size {
            return Err(Error::Integrity);
        }
        self.receipt.stored_len += size as u64 + FOOTER as u64;
        let footer = self.receipt.seal(&self.index);
        // Keep short writes linear in the metadata size. Recheck all entries
        // before and after the private write, and the job lease at every step.
        let live = || self.gate.live(self.engine, self.receipt.job);
        write_all(&mut self.out, &self.index, live)?;
        write_all(&mut self.out, &footer, live)?;
        check()?;
        self.out.flush()?;
        check()?;
        Ok(self.receipt)
    }
}
