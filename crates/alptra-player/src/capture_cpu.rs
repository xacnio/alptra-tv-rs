//! Frame capture from CPU frames: full-size stills and small colour samples.

use std::sync::Arc;

use alptra_frames::Frame as Picture;
use anyhow::{Context, Result};

use crate::pixels::average;
use crate::player::SurfaceInfo;

/// Frozen copy of a frame for the UI to draw.
pub struct Still {
    picture: Arc<Picture>,
}

impl Still {
    pub fn info(&self) -> SurfaceInfo {
        let p = &self.picture;
        SurfaceInfo { handle: 0, id: p.id, width: p.width, height: p.height }
    }
}

fn find(info: &SurfaceInfo) -> Result<Arc<Picture>> {
    Picture::find(info.id).context("the picture is gone")
}

/// Full-size still of the frame on `info`.
pub fn still(info: &SurfaceInfo) -> Result<Still> {
    Ok(Still { picture: find(info)?.copy() })
}

/// Frame on `info` averaged down to `width` x `height` BGRA.
pub fn sample(info: &SurfaceInfo, width: u32, height: u32) -> Result<Vec<u8>> {
    let picture = find(info)?;
    let rows = picture.pixels();
    Ok(average(&rows, picture.width as usize * 4, picture.width, picture.height, width, height))
}
