//! Image helpers: hashing, staging an image file for embedding, loading a staged image's bytes
//! (checked against the hash taken when it was staged, TAGGING_SPEC §9.7), and the neutral picture
//! form the format modules share.
//!
//! Images are never decoded, resized or converted (TAGGING_SPEC §9.6): only their header is
//! sniffed for the mime type and dimensions.

use std::path::Path;

use melatonin_core::tagedit::{EditOp, ImageSource, PictureRef, StagedImage};
use melatonin_core::tagmodel::{NativePicture, TagKind, sniff_image};
use sha2::{Digest, Sha256};

use crate::{Result, TagEditError, io_err};

/// Lower-case hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Stage an image file chosen by the user: hash it and sniff its type now.
pub fn stage_image_file(path: &Path) -> Result<StagedImage> {
    let bytes = std::fs::read(path).map_err(io_err(path))?;
    let (mime, width, height) = sniff_image(&bytes);
    if mime == "application/octet-stream" {
        return Err(TagEditError::Unsupported {
            what: format!(
                "using {} as a picture (not a PNG, JPEG, GIF, WebP or BMP image)",
                path.display()
            ),
        });
    }
    Ok(StagedImage {
        source: ImageSource::File(path.to_path_buf()),
        sha256: sha256_hex(&bytes),
        len: bytes.len(),
        mime: mime.to_owned(),
        width,
        height,
    })
}

/// Stage a picture that is embedded in another audio file (copying artwork between tracks).
pub fn stage_embedded(file: &Path, kind: TagKind, picture: &PictureRef) -> Result<StagedImage> {
    let bytes = crate::formats::picture_bytes(file, kind, picture)?;
    let (mime, width, height) = sniff_image(&bytes);
    Ok(StagedImage {
        source: ImageSource::Embedded {
            file: file.to_path_buf(),
            picture: picture.clone(),
        },
        sha256: sha256_hex(&bytes),
        len: bytes.len(),
        mime: mime.to_owned(),
        width,
        height,
    })
}

/// The exact bytes of a staged image. Fails if they no longer hash to what was staged.
pub fn load_staged(img: &StagedImage) -> Result<Vec<u8>> {
    let (bytes, path) = match &img.source {
        ImageSource::File(p) => (std::fs::read(p).map_err(io_err(p))?, p.clone()),
        ImageSource::Embedded { file, picture } => {
            // The block kind is not part of the source: try the file's blocks in turn.
            let tags = crate::formats::read(file)?;
            let mut found = None;
            for b in &tags.blocks {
                if let Ok(bytes) = crate::formats::picture_bytes(file, b.kind, picture) {
                    found = Some(bytes);
                    break;
                }
            }
            (
                found.ok_or_else(|| TagEditError::ImageChanged(file.clone()))?,
                file.clone(),
            )
        }
    };
    if sha256_hex(&bytes) != img.sha256 {
        return Err(TagEditError::ImageChanged(path));
    }
    Ok(bytes)
}

/// A picture in a format-neutral form, with its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pic {
    pub pic_type: u8,
    pub mime: String,
    pub description: String,
    pub data: Vec<u8>,
}

impl Pic {
    pub fn native(&self) -> NativePicture {
        let (sniffed, width, height) = sniff_image(&self.data);
        NativePicture {
            pic_type: self.pic_type,
            mime: if self.mime.is_empty() {
                sniffed.to_owned()
            } else {
                self.mime.clone()
            },
            description: self.description.clone(),
            width,
            height,
            len: self.data.len(),
            sha256: sha256_hex(&self.data),
        }
    }
}

/// Apply the picture ops of `kind` to `pics`, loading new images with `images`.
pub fn apply_picture_ops(
    pics: &mut Vec<Pic>,
    kind: TagKind,
    ops: &[EditOp],
    images: &dyn Fn(&StagedImage) -> Result<Vec<u8>>,
) -> Result<()> {
    let find = |pics: &[Pic], r: &PictureRef| -> Result<usize> {
        pics.iter()
            .enumerate()
            .filter(|(_, p)| sha256_hex(&p.data) == r.sha256)
            .nth(r.occurrence)
            .map(|(i, _)| i)
            .ok_or(melatonin_core::tagedit::ApplyError::PictureChanged.into())
    };
    for op in ops.iter().filter(|o| o.block() == kind) {
        match op {
            EditOp::AddPicture {
                pic_type,
                description,
                image,
                ..
            } => pics.push(Pic {
                pic_type: *pic_type,
                mime: image.mime.clone(),
                description: description.clone(),
                data: images(image)?,
            }),
            EditOp::ReplacePicture {
                target,
                pic_type,
                description,
                image,
                ..
            } => {
                let i = find(pics, target)?;
                if let Some(img) = image {
                    pics[i].data = images(img)?;
                    pics[i].mime.clone_from(&img.mime);
                }
                pics[i].pic_type = *pic_type;
                pics[i].description.clone_from(description);
            }
            EditOp::RemovePicture { target, .. } => {
                let i = find(pics, target)?;
                pics.remove(i);
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_is_lower_hex() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn staged_images_are_checked_again_when_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.png");
        let png = melatonin_testkit::solid_png(4, 3, [1, 2, 3]);
        #[allow(clippy::disallowed_methods)]
        std::fs::write(&p, &png).unwrap();
        let staged = stage_image_file(&p).unwrap();
        assert_eq!(
            (staged.mime.as_str(), staged.width, staged.height),
            ("image/png", Some(4), Some(3))
        );
        assert_eq!(load_staged(&staged).unwrap(), png);
        #[allow(clippy::disallowed_methods)]
        std::fs::write(&p, b"changed").unwrap();
        assert!(matches!(load_staged(&staged), Err(TagEditError::ImageChanged(_))));
        let txt = dir.path().join("a.txt");
        #[allow(clippy::disallowed_methods)]
        std::fs::write(&txt, b"hello").unwrap();
        assert!(stage_image_file(&txt).is_err());
    }
}
