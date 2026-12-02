//! Encodings of primitive values.

// TODO: need to figure out an equivalence relation for read_/write_coord and read_/write_angle

use std::io;

use bevy_math::Vec3;
use byteorder::{LittleEndian, ReadBytesExt};
use seismon_utils::{QAngles, QString};

pub(crate) type Reader<'a, 'b> = &'a mut &'b [u8];

pub(crate) fn read_coord(reader: Reader) -> io::Result<f32> {
    Ok(reader.read_i16::<LittleEndian>()? as f32 / 8.0)
}

pub(crate) fn read_coord_vector3(reader: Reader) -> io::Result<Vec3> {
    Ok(Vec3::new(read_coord(reader)?, read_coord(reader)?, read_coord(reader)?))
}

pub(crate) fn write_coord(out: &mut Vec<u8>, coord: f32) {
    // Wraps, like `MSG_WriteShort`.
    out.extend_from_slice(&((coord * 8.0) as i32 as i16).to_le_bytes());
}

pub(crate) fn write_coord_vector3(out: &mut Vec<u8>, coords: Vec3) {
    for coord in coords.to_array() {
        write_coord(out, coord);
    }
}

/// Map from `0..256` to `0..360`
pub(crate) fn read_angle(reader: Reader) -> io::Result<f32> {
    Ok(reader.read_i8()? as f32 * (360.0 / 256.0))
}

pub(crate) fn read_angle_vector3(reader: Reader) -> io::Result<QAngles> {
    Ok([read_angle(reader)?, read_angle(reader)?, read_angle(reader)?].into())
}

/// Converts an angle in degrees to a byte.
///
/// Equivalent to `MSG_WriteAngle`.
pub fn write_angle_byte(angle: f32) -> u8 {
    // C float-to-int wraps, but in Rust it truncates. We cast
    // to a larger int first to ensure that we wrap here.
    (((angle as i32) * 256 / 360) & 255) as u8
}

pub(crate) fn write_angle(out: &mut Vec<u8>, angle: f32) {
    out.push(write_angle_byte(angle));
}

pub(crate) fn write_angle_vector3(out: &mut Vec<u8>, angles: QAngles) {
    for angle in angles.to_array() {
        write_angle(out, angle);
    }
}

/// Equivalent to `MSG_ReadAngle16`.
pub(crate) fn read_angle16(reader: Reader) -> io::Result<f32> {
    Ok(reader.read_i16::<LittleEndian>()? as f32 * (360.0 / 65536.0))
}

/// Equivalent to `MSG_WriteAngle16`.
pub(crate) fn write_angle16(out: &mut Vec<u8>, angle: f32) {
    let short = ((angle * 65536.0 / 360.0).round() as i32 & 0xFFFF) as u16;
    out.extend_from_slice(&short.to_le_bytes());
}

pub(crate) fn read_string(reader: Reader) -> io::Result<QString> {
    seismon_utils::read_cstring(reader)
}

pub(crate) fn write_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes);
    out.push(0);
}

pub(crate) fn write_u8(out: &mut Vec<u8>, v: u8) {
    out.push(v);
}

pub(crate) fn write_i8(out: &mut Vec<u8>, v: i8) {
    out.push(v as u8);
}

pub(crate) fn write_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn write_i16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn write_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

pub(crate) fn write_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// The low byte of `v`, as Quake sends values that may not fit in a byte.
pub(crate) fn low_byte(v: u32) -> u8 {
    v as u8
}

/// `v`, saturated to fit in a byte.
pub(crate) fn sat_u8(v: u32) -> u8 {
    v.min(u8::MAX as u32) as u8
}

/// `v`, saturated to fit in a short.
pub(crate) fn sat_i16(v: i32) -> i16 {
    v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// Equivalent to `ENTALPHA_ENCODE`, for an alpha that isn't the default.
pub(crate) fn encode_alpha(alpha: f32) -> u8 {
    (alpha * 254.0 + 1.0).clamp(1.0, 255.0).round() as u8
}

/// Equivalent to `ENTALPHA_DECODE`.
pub(crate) fn decode_alpha(alpha: u8) -> f32 {
    match alpha {
        0 => seismon_net::DEFAULT_ALPHA,
        a => (a - 1) as f32 / 254.0,
    }
}

/// Equivalent to `ENTSCALE_DECODE`.
pub(crate) fn decode_scale(scale: u8) -> f32 {
    scale as f32 / 16.0
}

/// Converts a byte (`0..=255`) to a fraction (`0..=1`).
pub(crate) fn byte_to_unit(b: u8) -> f32 {
    b as f32 / 255.0
}

/// Converts a fraction (`0..=1`) to a byte (`0..=255`).
pub(crate) fn unit_to_byte(f: f32) -> u8 {
    (f * 255.0).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_angle_wraps() {
        assert_eq!(write_angle_byte(0.), 0);
        assert_eq!(write_angle_byte(90.), 64);
        assert_eq!(write_angle_byte(-90.), 192);
        assert_eq!(write_angle_byte(360.), 0);
        assert_eq!(write_angle_byte(450.), 64);
        assert_eq!(write_angle_byte(1.9), 0);
    }

    #[test]
    fn write_angle_does_not_saturate() {
        // `write_angle` used to cast with `as i8`, which saturates
        for angle in [270., 370., 540., -200., 1000., -1000.] {
            let mut buf = Vec::new();
            write_angle(&mut buf, angle);
            assert_eq!(buf, [write_angle_byte(angle)], "angle {angle}");
        }
        // 1000 truncates to 711 byte units, which wraps to 199 (~280deg).
        assert_eq!(write_angle_byte(1000.), 199);
        // -200 truncates to -142 byte units, which wraps to 114 (~160deg).
        assert_eq!(write_angle_byte(-200.), 114);
    }

    #[test]
    fn angle16_round_trips() {
        for angle in [0., 90., -90., 45.5, 179.9] {
            let mut buf = Vec::new();
            write_angle16(&mut buf, angle);
            let read = read_angle16(&mut buf.as_slice()).unwrap();
            assert!((read - angle).abs() < 0.01, "{angle} -> {read}");
        }
    }

    #[test]
    fn alpha_round_trips() {
        assert_eq!(decode_alpha(0), 1.0);
        assert_eq!(encode_alpha(1.0), 255);
        assert_eq!(encode_alpha(0.0), 1);
        assert_eq!(decode_alpha(encode_alpha(0.5)), 127.0 / 254.0);
    }
}
