use std::io::{self, Read, Write};

/// Serialized pipe capacity, sized for the worker heap, not the model context.
pub const FRAME: usize = 8 << 20;

pub fn read(mut pipe: impl Read) -> io::Result<String> {
    let mut header = [0; 4];
    pipe.read_exact(&mut header)?;
    let length = u32::from_be_bytes(header) as usize;
    if length > FRAME {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; length];
    pipe.read_exact(&mut bytes)?;
    String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
}

pub fn write(mut pipe: impl Write, text: &str) -> io::Result<()> {
    if text.len() > FRAME {
        return Err(io::ErrorKind::InvalidData.into());
    }
    pipe.write_all(&(text.len() as u32).to_be_bytes())?;
    pipe.write_all(text.as_bytes())?;
    pipe.flush()
}
