//! Each channel has independent history. Dispatch sample width and the
//! recorded order once per channel. Work in the ring of the sample width.
//! Higher bits of the accumulators do not affect the lower output bits.

fn value<const W: usize>(input: &[u8; W]) -> u32 {
    let mut bytes = [0; 4];
    bytes[..W].copy_from_slice(input);
    let v = u32::from_le_bytes(bytes);
    if W == 1 { v ^ 128 } else { v }
}

fn fold<const W: usize>(v: u32) -> u32 {
    let shift = 32 - 8 * W;
    let signed = ((v << shift) as i32) >> shift;
    ((signed << 1) ^ (signed >> 31)) as u32
}

fn choose<const W: usize>(input: &[[u8; W]], stride: usize) -> u8 {
    // Keep the APD1 prefix length, bit-length score and low-order tie rule.
    let (mut last, mut delta) = (0, 0);
    let mut sums = [0u32; 3];
    for word in input.iter().step_by(stride).take(4096) {
        let sample = value(word);
        let diff = sample.wrapping_sub(last);
        for (sum, v) in sums
            .iter_mut()
            .zip([sample, diff, diff.wrapping_sub(delta)])
        {
            *sum += 32 - fold::<W>(v).leading_zeros();
        }
        last = sample;
        delta = diff;
    }
    (0..3).min_by_key(|&i| sums[i]).unwrap() as u8
}

fn pack<const W: usize, const ORDER: usize>(input: &[[u8; W]], stride: usize, out: &mut [u8]) {
    let mut planes = out.chunks_exact_mut(out.len() / W);
    let mut lanes: [&mut [u8]; W] = std::array::from_fn(|_| planes.next().unwrap());
    let (mut last, mut delta) = (0, 0);
    for (i, word) in input.iter().step_by(stride).enumerate() {
        let sample = value(word);
        let diff = sample.wrapping_sub(last);
        let residual = match ORDER {
            0 => sample,
            1 => diff,
            _ => diff.wrapping_sub(delta),
        };
        last = sample;
        delta = diff;
        for (plane, b) in lanes.iter_mut().zip(fold::<W>(residual).to_le_bytes()) {
            plane[i] = b;
        }
    }
}

fn unpack<const W: usize, const ORDER: usize>(input: &[u8], stride: usize, out: &mut [[u8; W]]) {
    let mut planes = input.chunks_exact(input.len() / W);
    let lanes: [&[u8]; W] = std::array::from_fn(|_| planes.next().unwrap());
    let (mut last, mut delta) = (0u32, 0u32);
    for (i, word) in out.iter_mut().step_by(stride).enumerate() {
        let mut bytes = [0; 4];
        for (b, plane) in bytes.iter_mut().zip(lanes) {
            *b = plane[i];
        }
        let code = u32::from_le_bytes(bytes);
        let residual = (code >> 1) ^ 0u32.wrapping_sub(code & 1);
        // Invert second differences with two running sums.
        if ORDER == 2 {
            delta = delta.wrapping_add(residual);
        }
        last = match ORDER {
            0 => residual,
            1 => last.wrapping_add(residual),
            _ => last.wrapping_add(delta),
        };
        let sample = if W == 1 { last ^ 128 } else { last };
        word.copy_from_slice(&sample.to_le_bytes()[..W]);
    }
}

pub(super) fn forward<const W: usize>(input: &[u8], orders: &mut [u8], out: &mut [u8]) {
    let channels = orders.len();
    let (samples, _) = input.as_chunks::<W>();
    let channel_len = input.len() / channels;
    for (ch, (order, planes)) in orders
        .iter_mut()
        .zip(out.chunks_exact_mut(channel_len))
        .enumerate()
    {
        let lane = &samples[ch..];
        *order = choose(lane, channels);
        match *order {
            0 => pack::<W, 0>(lane, channels, planes),
            1 => pack::<W, 1>(lane, channels, planes),
            _ => pack::<W, 2>(lane, channels, planes),
        }
    }
}

pub(super) fn reverse<const W: usize>(input: &[u8], orders: &[u8], out: &mut [u8]) {
    let channels = orders.len();
    let (samples, _) = out.as_chunks_mut::<W>();
    let channel_len = input.len() / channels;
    for (ch, (&order, planes)) in orders
        .iter()
        .zip(input.chunks_exact(channel_len))
        .enumerate()
    {
        let lane = &mut samples[ch..];
        match order {
            0 => unpack::<W, 0>(planes, channels, lane),
            1 => unpack::<W, 1>(planes, channels, lane),
            _ => unpack::<W, 2>(planes, channels, lane),
        }
    }
}
