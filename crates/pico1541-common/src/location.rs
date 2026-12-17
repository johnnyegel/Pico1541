use core::str::{from_utf8, FromStr};
use heapless::{String, Vec};

const LOCATION_FORMAT_VERSION: u8 = 1;
const KIND_ROOT: u8 = 0;
const KIND_VIRTUAL_DIR: u8 = 1;
const KIND_DISK_IMAGE: u8 = 2;

#[derive(Clone, PartialEq, Eq, Debug, Default)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum DriveLocation {
    /// Top-level root container presenting "INTERNAL" and "SD CARD".
    #[default]
    Root,

    /// Virtual directory listing within either Internal flash (/files) or SD card.
    VirtualDirectory {
        path: String<128>,
        use_internal: bool,
    },

    /// A mounted disk image file (.D64, .G64, .NIB).
    DiskImage {
        path: String<128>,
        use_internal: bool,
    },
}

impl DriveLocation {
    pub fn is_root(&self) -> bool {
        matches!(self, Self::Root)
    }

    pub fn use_internal(&self) -> bool {
        match self {
            Self::Root => false,
            Self::VirtualDirectory { use_internal, .. }
            | Self::DiskImage { use_internal, .. } => *use_internal,
        }
    }

    pub fn path(&self) -> &str {
        match self {
            Self::Root => "/",
            Self::VirtualDirectory { path, .. }
            | Self::DiskImage { path, .. } => path.as_str(),
        }
    }

    /// Serializes this location into a compact versioned byte buffer:
    /// `[version, kind, use_internal, path_len, path_bytes...]`.
    pub fn to_bytes(&self) -> Vec<u8, 132> {
        let mut buf = Vec::<u8, 132>::new();
        let _ = buf.push(LOCATION_FORMAT_VERSION);
        match self {
            Self::Root => {
                let _ = buf.push(KIND_ROOT);
                let _ = buf.push(0);
                let _ = buf.push(0);
            }
            Self::VirtualDirectory { path, use_internal } => {
                let bytes = path.as_bytes();
                let _ = buf.push(KIND_VIRTUAL_DIR);
                let _ = buf.push(u8::from(*use_internal));
                let _ = buf.push(bytes.len() as u8);
                let _ = buf.extend_from_slice(bytes);
            }
            Self::DiskImage { path, use_internal } => {
                let bytes = path.as_bytes();
                let _ = buf.push(KIND_DISK_IMAGE);
                let _ = buf.push(u8::from(*use_internal));
                let _ = buf.push(bytes.len() as u8);
                let _ = buf.extend_from_slice(bytes);
            }
        }
        buf
    }

    /// Deserializes a location previously written by [`Self::to_bytes`].
    /// Returns `None` if the buffer is truncated, has an unknown version/kind,
    /// or contains invalid UTF-8 / empty path for non-root variants.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 4 || bytes[0] != LOCATION_FORMAT_VERSION {
            return None;
        }
        let kind = bytes[1];
        let use_internal = bytes[2] != 0;
        let path_len = bytes[3] as usize;
        if path_len > 128 || bytes.len() < 4 + path_len {
            return None;
        }

        match kind {
            KIND_ROOT => Some(Self::Root),
            KIND_VIRTUAL_DIR | KIND_DISK_IMAGE => {
                if path_len == 0 {
                    return None;
                }
                let path_str = from_utf8(&bytes[4..4 + path_len]).ok()?;
                let path = String::from_str(path_str).ok()?;
                if kind == KIND_VIRTUAL_DIR {
                    Some(Self::VirtualDirectory { path, use_internal })
                } else {
                    Some(Self::DiskImage { path, use_internal })
                }
            }
            _ => None,
        }
    }
}
