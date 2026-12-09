//! Little-endian instruction data reader.

use pinocchio::error::ProgramError;

use crate::Error;

/// A cursor over instruction data. Every read fails with
/// [`Error::InvalidInstruction`] when the data runs out.
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    /// The next `N` bytes.
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N], ProgramError> {
        Ok(self
            .slice(N)?
            .try_into()
            .map_err(|_| Error::InvalidInstruction)?)
    }
    /// The next `len` bytes, for variable-length payloads.
    pub fn slice(&mut self, len: usize) -> Result<&'a [u8], ProgramError> {
        if self.0.len() < len {
            return Err(Error::InvalidInstruction.into());
        }
        let (head, tail) = self.0.split_at(len);
        self.0 = tail;
        Ok(head)
    }
    pub fn u8(&mut self) -> Result<u8, ProgramError> {
        Ok(self.array::<1>()?[0])
    }
    pub fn u16(&mut self) -> Result<u16, ProgramError> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    pub fn u32(&mut self) -> Result<u32, ProgramError> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub fn i32(&mut self) -> Result<i32, ProgramError> {
        Ok(i32::from_le_bytes(self.array()?))
    }
    pub fn u64(&mut self) -> Result<u64, ProgramError> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub fn i64(&mut self) -> Result<i64, ProgramError> {
        Ok(i64::from_le_bytes(self.array()?))
    }
    pub fn key(&mut self) -> Result<[u8; 32], ProgramError> {
        self.array()
    }
    /// Fails unless every byte was read: use it to refuse trailing data.
    pub fn end(&self) -> Result<(), ProgramError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Error::InvalidInstruction.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_little_endian_and_refuses_short_data() {
        let data = [
            7u8, 1, 2, 3, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 9, 9,
        ];
        let mut r = Reader(&data);
        assert_eq!(r.u8().unwrap(), 7);
        assert_eq!(r.u16().unwrap(), 0x0201);
        assert_eq!(r.u32().unwrap(), 3);
        assert_eq!(r.i64().unwrap(), -1);
        assert!(r.end().is_err());
        assert_eq!(r.slice(2).unwrap(), &[9, 9]);
        assert!(r.end().is_ok());
        let short: ProgramError = Error::InvalidInstruction.into();
        assert_eq!(r.u8().unwrap_err(), short);
        let mut r = Reader(&[0xfe, 0xff, 0xff, 0xff, 0, 0, 0, 0x80, 1]);
        assert_eq!((r.i32().unwrap(), r.i32().unwrap()), (-2, i32::MIN));
        assert_eq!(r.i32().unwrap_err(), short);
        // A failed read consumes nothing.
        let mut r = Reader(&data[..5]);
        assert!(r.u64().is_err() && r.key().is_err());
        assert_eq!(r.u32().unwrap(), 0x0302_0107);
    }
}
