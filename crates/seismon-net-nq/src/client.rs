//! Client-to-server messages.

use byteorder::{LittleEndian, ReadBytesExt};
use num::FromPrimitive;
use num_derive::FromPrimitive;
use seismon_net::{ButtonFlags, ClientCmd, EncodeError, NetError};

use crate::{Nq, NqVariant, codec::*};

/// `clc_*`
#[derive(FromPrimitive)]
enum ClientCmdCode {
    Bad = 0,
    NoOp = 1,
    Disconnect = 2,
    Move = 3,
    StringCmd = 4,
}

impl<V> Nq<V>
where
    V: NqVariant,
{
    pub(crate) fn encode_client(cmd: &ClientCmd, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        let code = |out: &mut Vec<u8>, code: ClientCmdCode| write_u8(out, code as u8);

        match *cmd {
            ClientCmd::Bad => code(out, ClientCmdCode::Bad),
            ClientCmd::NoOp => code(out, ClientCmdCode::NoOp),
            ClientCmd::Disconnect => code(out, ClientCmdCode::Disconnect),
            ClientCmd::Move {
                delta_time,
                angles,
                fwd_move,
                side_move,
                up_move,
                button_flags,
                impulse,
            } => {
                code(out, ClientCmdCode::Move);
                // Delta time is in ms for this field.
                write_f32(out, seismon_utils::duration_to_f32(delta_time) * 1000.);
                if V::FITZQUAKE {
                    for angle in angles.to_array() {
                        write_angle16(out, angle);
                    }
                } else {
                    write_angle_vector3(out, angles);
                }
                write_i16(out, sat_i16(fwd_move));
                write_i16(out, sat_i16(side_move));
                write_i16(out, sat_i16(up_move));
                write_u8(out, button_flags.bits());
                write_u8(out, low_byte(impulse));
            }
            ClientCmd::StringCmd { ref cmd } => {
                code(out, ClientCmdCode::StringCmd);
                write_string(out, cmd.as_bytes());
            }
        }

        Ok(())
    }

    pub(crate) fn decode_client(reader: Reader) -> Result<Option<ClientCmd>, NetError> {
        if reader.is_empty() {
            return Ok(None);
        }

        let code_val = reader.read_u8()?;
        let Some(code) = ClientCmdCode::from_u8(code_val) else {
            return Err(NetError::invalid_data(format!("Invalid client command code: {code_val}")));
        };

        let cmd = match code {
            ClientCmdCode::Bad => ClientCmd::Bad,
            ClientCmdCode::NoOp => ClientCmd::NoOp,
            ClientCmdCode::Disconnect => ClientCmd::Disconnect,
            ClientCmdCode::Move => {
                let delta_time =
                    seismon_utils::duration_from_f32(reader.read_f32::<LittleEndian>()? / 1000.);
                let angles = if V::FITZQUAKE {
                    [read_angle16(reader)?, read_angle16(reader)?, read_angle16(reader)?].into()
                } else {
                    read_angle_vector3(reader)?
                };
                let fwd_move = reader.read_i16::<LittleEndian>()? as i32;
                let side_move = reader.read_i16::<LittleEndian>()? as i32;
                let up_move = reader.read_i16::<LittleEndian>()? as i32;
                let button_flags_val = reader.read_u8()?;
                let button_flags = match ButtonFlags::from_bits(button_flags_val) {
                    Some(bf) => bf,
                    None => {
                        bevy_log::error!("Invalid value for button flags: {button_flags_val:x}");
                        ButtonFlags::from_bits_truncate(button_flags_val)
                    }
                };
                let impulse = reader.read_u8()? as u32;
                ClientCmd::Move {
                    delta_time,
                    angles,
                    fwd_move,
                    side_move,
                    up_move,
                    button_flags,
                    impulse,
                }
            }
            ClientCmdCode::StringCmd => {
                let cmd = read_string(reader)?.into_str().into_owned().into();
                ClientCmd::StringCmd { cmd }
            }
        };

        Ok(Some(cmd))
    }
}
