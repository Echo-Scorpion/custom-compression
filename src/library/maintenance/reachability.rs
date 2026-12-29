use super::{
    Disposition, RetentionPlan,
    inventory::{Inventory, Object, Role},
};
use crate::{
    Error, Result,
    library::{
        Key, Library, ManagedStore, Selection, Session,
        recipe::{self, Link},
    },
};
use std::collections::BTreeMap;

fn mark(
    objects: &mut BTreeMap<Key, Object>,
    key: Key,
    length: u32,
    disposition: Disposition,
) -> Result<()> {
    let object = objects.get_mut(&key).ok_or(Error::Missing)?;
    if object.expected.len != u64::from(length) {
        return Err(Error::Integrity);
    }
    object.role = match (object.role, disposition) {
        (Role::Root(_), _) => return Err(Error::Integrity),
        (Role::Protected, _) => Role::Protected,
        (_, Disposition::Retire) => Role::Released,
        _ => Role::Protected,
    };
    Ok(())
}

fn charge(remaining: &mut u64, n: u64) -> Result<()> {
    *remaining = remaining
        .checked_sub(n)
        .ok_or(Error::Limit("retention review work"))?;
    Ok(())
}

impl Inventory<'_> {
    pub fn trace<S: ManagedStore>(
        &mut self,
        lib: &Library<S>,
        plan: RetentionPlan<'_>,
        check: &impl Fn() -> Result<()>,
    ) -> Result<()> {
        let scope = plan.scope;
        let limits = lib.engine.limits();
        for (&key, &&(selection, disposition)) in &self.roots {
            check()?;
            let pin = selection.source();
            let root = Key::Manifest(pin.revision);
            let &&(parent, status) = self.roots.get(&root).ok_or(Error::Missing)?;
            if parent != Selection::Original(pin)
                || (status == Disposition::Retire && disposition != status)
            {
                return Err(Error::Conflict);
            }
            // Reserve the logical output and all parsed metadata, even for
            // repeated links or use of a single source by thousands of views.
            let entry = selection.entry();
            charge(&mut self.remaining, entry.output.len)?;
            charge(&mut self.remaining, self.objects[&root].expected.len)?;
            charge(&mut self.remaining, self.objects[&key].expected.len)?;
            if let Some(view) = selection.view() {
                charge(&mut self.remaining, self.objects[&key].expected.len)?;
                let data = lib.store.get(key, limits.metadata_cap())?;
                for link in recipe::parse(&data, view, limits)? {
                    if let Link::Literal(p) = link {
                        mark(
                            &mut self.objects,
                            Key::Block(scope, p.hash),
                            p.stored,
                            disposition,
                        )?;
                    }
                }
            } else {
                let manifest = lib.manifest(pin, usize::MAX)?;
                for (id, size) in manifest.dictionaries {
                    mark(
                        &mut self.objects,
                        Key::Dictionary(scope, id),
                        size,
                        disposition,
                    )?;
                }
                for p in manifest.parts {
                    mark(
                        &mut self.objects,
                        Key::Block(scope, p.hash),
                        p.stored,
                        disposition,
                    )?;
                }
            }
            // Validate actual content through the same checked path as a new
            // reader, including dictionary resolution and source-bound recipes.
            let trusted = |revision, action| {
                revision == pin.revision && action == entry.online() && check().is_ok()
            };
            let reader = lib.reader(pin, &trusted);
            let (stats, _) = reader.visit(
                selection.view(),
                &mut Session::default(),
                self.remaining,
                |_, _, _| Ok(()),
            )?;
            charge(&mut self.remaining, stats.decoded_bytes)?;
            check()?;
        }
        Ok(())
    }
}
