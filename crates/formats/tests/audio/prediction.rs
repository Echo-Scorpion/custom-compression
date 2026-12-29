//! Independent signed arithmetic and explicit planar layout. Preserve APD1
//! output and decode arbitrary legal orders, including non-optimal choices.
use compression_formats::audio::{Pcm, PcmDelta};
use custom_compression::Transform;

fn reference(pcm: Pcm, input: &[u8], forced: Option<u8>) -> Vec<u8> {
    let frames = input.len() / pcm.frame_bytes();
    let bits = pcm.bits;
    let width = usize::from(bits / 8);
    let modulus = 1_i64 << bits;
    let half = modulus / 2;
    let wrap = |n: i64| (n + half).rem_euclid(modulus) - half;
    let mut out = vec![0; 16 + input.len()];
    out[..4].copy_from_slice(b"APD1");
    out[4] = pcm.channels as u8;
    out[5] = bits as u8;
    for ch in 0..usize::from(pcm.channels) {
        let mut scores = [0u64; 3];
        let (mut a, mut b) = (0, 0);
        let mut codes = Vec::new();
        for (i, frame) in input.chunks_exact(pcm.frame_bytes()).enumerate() {
            let mut value = 0_i64;
            for &byte in frame[ch * width..(ch + 1) * width].iter().rev() {
                value = value * 256 + i64::from(byte);
            }
            value = if bits == 8 { value - 128 } else { wrap(value) };
            let row = [0, b, 2 * b - a].map(|p| {
                let delta = wrap(value - p);
                if delta < 0 {
                    (-2 * delta - 1) as u32
                } else {
                    (2 * delta) as u32
                }
            });
            if i < 4096 {
                for (total, value) in scores.iter_mut().zip(row) {
                    if value > 0 {
                        *total += 1 + u64::from(value.ilog2());
                    }
                }
            }
            codes.push(row);
            (a, b) = (b, value);
        }
        let best = forced.unwrap_or_else(|| (0..=2).min_by_key(|&i| scores[i as usize]).unwrap());
        out[8 + ch] = best;
        for lane in 0..width {
            for (i, row) in codes.iter().enumerate() {
                out[16 + frames * (ch * width + lane) + i] = row[best as usize].to_le_bytes()[lane];
            }
        }
    }
    out
}

#[test]
fn prediction_matches_the_signed_reference_across_layouts_widths_and_prefix_boundaries() {
    let mut state = 111_u32;
    for bits in [8, 16, 24, 32] {
        for channels in 1..=8 {
            let format = Pcm {
                bits,
                channels,
                rate: 768000,
            };
            let width = usize::from(bits / 8);
            let enc = PcmDelta::new(format).unwrap();
            for n in [1, 2, 3, 31, 4095, 4096, 4097, 7231] {
                let mut pcm = Vec::new();
                for i in 0u32..n {
                    for ch in 0..channels {
                        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                        let k = i + u32::from(ch);
                        let v = if i >= 4096 {
                            state
                        } else {
                            match ch % 6 {
                                0 => k.wrapping_mul(31897).wrapping_sub(11),
                                1 => state,
                                2 => {
                                    if k % 2 == 0 {
                                        1 << (bits - 1)
                                    } else {
                                        (1 << (bits - 1)) - 1
                                    }
                                }
                                3 => {
                                    if bits == 8 {
                                        128
                                    } else {
                                        0
                                    }
                                }
                                4 => k * k,
                                _ => u32::MAX,
                            }
                        };
                        pcm.extend_from_slice(&v.to_le_bytes()[..width]);
                    }
                }
                let expected = reference(format, &pcm, None);
                let mut actual = vec![0x55; expected.len() + 11];
                let size = enc.forward(&pcm, &mut actual).unwrap();
                assert_eq!(&actual[..size], expected, "{bits}/{channels}/{n}");
                assert_eq!(&actual[size..], [0x55; 11]);
                for order in [None, Some(0), Some(1), Some(2)] {
                    if n > 31 && order.is_some() {
                        continue;
                    }
                    let data = reference(format, &pcm, order);
                    let mut out = vec![0x2d; pcm.len()];
                    assert_eq!(
                        PcmDelta::reader().reverse(&data, &mut out).unwrap(),
                        pcm.len()
                    );
                    assert_eq!(out, pcm, "{bits}/{channels}/{n} {order:?}");
                }
            }
        }
    }
}
