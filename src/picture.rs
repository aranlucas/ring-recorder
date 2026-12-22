use anyhow::{Result, ensure};
use jpeg_encoder::{ColorType, Encoder};
use rust_h264::{
    decoder::OrderedDecoder,
    nal::{NalUnitType, parse_avcc},
};

const LONGEST_SIDE: usize = 960;

/// Decodes keyframes, each after its parameter sets, and draws them side by side.
pub fn jpeg(keyframes: &[u8]) -> Result<Vec<u8>> {
    let (pixels, width, height) = pixels(keyframes)?;
    let mut out = vec![];
    Encoder::new(&mut out, 80).encode(
        &pixels,
        width.try_into()?,
        height.try_into()?,
        ColorType::Ycbcr,
    )?;
    Ok(out)
}

fn pixels(keyframes: &[u8]) -> Result<(Vec<u8>, usize, usize)> {
    let mut frames = vec![];
    let mut decoder = OrderedDecoder::new();
    for nal in parse_avcc(keyframes, 4) {
        // The keyframes are not neighbors, so each gets a decoder of its own.
        if nal.nal_unit_type == NalUnitType::Sps {
            frames.extend(decoder.flush());
            decoder = OrderedDecoder::new();
        }
        let decoded = decoder.decode_nal(&nal);
        frames.extend(decoded.map_err(|e| anyhow::anyhow!("{e:?}"))?);
    }
    frames.extend(decoder.flush());
    ensure!(!frames.is_empty(), "no picture in the keyframes");
    let mut width = 0;
    let mut rows: Vec<Vec<u8>> = vec![];
    for frame in frames {
        ensure!(frame.bit_depth == 8, "unsupported bit depth");
        let (w, h) = (frame.width as usize, frame.height as usize);
        let chroma = frame.chroma_width() as usize;
        let chroma_step = h.div_ceil(frame.v.len() / chroma.max(1));
        let step = w.max(h).div_ceil(LONGEST_SIDE);
        width += w / step;
        rows.resize(rows.len().max(h / step), vec![]);
        for (y, row) in rows.iter_mut().enumerate().take(h / step) {
            for x in 0..w / step {
                let sum: usize = (0..step * step)
                    .map(|i| frame.y[(y * step + i / step) * w + x * step + i % step] as usize)
                    .sum();
                let at = (y * step / chroma_step) * chroma + (x * step / 2).min(chroma - 1);
                // Video leaves headroom around black and white that JPEG does not.
                let wide = |v: f32, zero: f32, range: f32| {
                    ((v - zero) * 255. / range + if zero > 16. { 128. } else { 0. }) as u8
                };
                row.push(wide(sum as f32 / (step * step) as f32, 16., 219.));
                row.push(wide(frame.u[at].into(), 128., 224.));
                row.push(wide(frame.v[at].into(), 128., 224.));
            }
        }
    }
    let height = rows.len();
    let pixels = rows.concat();
    ensure!(
        pixels.len() == width * height * 3,
        "keyframes differ in size"
    );
    Ok((pixels, width, height))
}

#[test]
fn draws_what_the_camera_saw() {
    // Colors that ffmpeg decodes from the same keyframe, at full range.
    let bars = [
        (20, [76, 85, 255]),
        (60, [150, 45, 22]),
        (140, [226, 0, 148]),
        (180, [29, 255, 108]),
        (300, [179, 171, 0]),
    ];
    let nals = crate::video::tests::nals();
    let avcc = |nals: &[&[u8]]| -> Vec<u8> {
        let nal = |n: &&[u8]| [&(n.len() as u32).to_be_bytes(), *n].concat();
        nals.iter().flat_map(nal).collect()
    };
    let keyframe = nals.iter().position(|n| n[0] & 31 == 5).unwrap();
    let still = [avcc(&nals[..2]), avcc(&nals[keyframe..=keyframe])].concat();
    let (pixels, width, height) = pixels(&[still.clone(), still].concat()).unwrap();
    assert_eq!((width, height), (640, 180));
    for (x, color) in bars {
        for x in [x, x + 320] {
            let at = (170 * width + x) * 3;
            let near = pixels[at..at + 3].iter().zip(color);
            assert!(
                near.clone().all(|(a, b)| a.abs_diff(b) < 3),
                "{x}: {near:?}"
            );
        }
    }
}
