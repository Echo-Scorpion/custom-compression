use super::{Pin, ViewPin, ViewSpec};
use crate::{
    Digest, Error, Identity, Result, digest,
    wire::{self, Input},
};

/// Pin from the independently protected host catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Original(Pin),
    View(ViewPin),
}
impl Selection {
    pub fn source(self) -> Pin {
        match self {
            Self::Original(pin) => pin,
            Self::View(view) => view.source,
        }
    }
    pub fn view(self) -> Option<ViewPin> {
        match self {
            Self::Original(_) => None,
            Self::View(view) => Some(view),
        }
    }
    /// Identity of the intended output. Never substitute a view for the source.
    pub fn output(self) -> Identity {
        self.view()
            .map_or(self.source().original, |view| view.output)
    }
    /// Store the artifact in the trusted catalog. A view pin contains source
    /// metadata and must not be sent to a view-only recipient.
    pub fn to_bytes(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(260);
        out.extend_from_slice(if self.view().is_some() {
            b"CVP1"
        } else {
            b"CPN1"
        });
        self.source().write(&mut out);
        if let Some(view) = self.view() {
            view.spec.write(&mut out);
            wire::identity(&mut out, view.output);
            out.extend_from_slice(&view.recipe);
        }
        out
    }

    /// Verify against an independent pin-file digest before using the selected
    /// identifiers. Authority and currency are separate host responsibilities.
    pub fn from_bytes(bytes: &[u8], expected: Digest) -> Result<Self> {
        if !matches!(bytes.len(), 116 | 260) || digest(bytes) != expected {
            return Err(Error::Integrity);
        }
        let mut src = Input(bytes);
        let tag = src.bytes(4)?;
        let source = Pin::parse(&mut src)?;
        let selection = match tag {
            b"CPN1" => Self::Original(source),
            b"CVP1" => Self::View(ViewPin {
                source,
                spec: ViewSpec::parse(&mut src)?,
                output: src.identity()?,
                recipe: src.array()?,
            }),
            _ => return Err(Error::Invalid("pin format")),
        };
        src.finish()?;
        Ok(selection)
    }
}
