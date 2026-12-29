//! Read the exact CVR1 declarations kept in the directory. A reader still
//! requires a separately approved view pin on every view operation.
use super::{
    CompactLimits,
    index::{Object, Role},
};
use crate::{
    Digest, Engine, Error, Result,
    library::{
        Pin,
        recipe::{self, Link},
    },
    wire::Input,
};

pub(super) struct Recipe {
    pub hash: Digest,
    pub start: u32,
    pub len: u32,
}

pub(super) struct Recipes<'a> {
    pub prefix: &'a [u8],
    pub start: usize,
    pub count: usize,
    pub source: Pin,
}

impl Recipes<'_> {
    pub fn collect(
        self,
        engine: &Engine,
        limits: CompactLimits,
        objects: &mut Vec<Object>,
        available: usize,
    ) -> Result<(Vec<Recipe>, u64)> {
        let mut src = Input(&self.prefix[self.start..]);
        if self.count > limits.max_views || self.count > src.0.len() / (4 + recipe::HEADER) {
            return Err(Error::Limit("compact views"));
        }
        let mut views = Vec::new();
        super::reserve_table(
            &mut views,
            self.count,
            available
                .checked_sub(objects.capacity() * size_of::<Object>())
                .ok_or(Error::Limit("compact tables"))?,
        )?;
        let cap = available - views.capacity() * size_of::<Recipe>();
        let mut view_bytes = 0u64;
        for i in 0..self.count {
            engine.checkpoint()?;
            let len = src.u32()?;
            if len as usize > engine.limits().metadata_cap() {
                return Err(Error::Limit("compact recipe"));
            }
            let start = (self.prefix.len() - src.0.len()) as u32;
            let data = src.bytes(len as usize)?;
            let record = recipe::Record::in_directory(data, self.source, engine.limits())?;
            let pin = record.pin;
            view_bytes = view_bytes
                .checked_add(pin.output.len)
                .filter(|&n| n <= limits.max_view_bytes)
                .ok_or(Error::Limit("compact view output"))?;
            super::reserve_table(objects, record.literals, cap)?;
            record.visit(|link| {
                if let Link::Literal(p) = link {
                    objects.push(Object::part(p, objects.len(), Role::Literal(i as u32)));
                }
            })?;
            views.push(Recipe {
                hash: pin.recipe,
                start,
                len,
            });
        }
        src.finish()?;
        views.sort_unstable_by_key(|v| v.hash);
        if views.windows(2).any(|p| p[0].hash == p[1].hash) {
            return Err(Error::Invalid("duplicate compact view"));
        }
        Ok((views, view_bytes))
    }
}
