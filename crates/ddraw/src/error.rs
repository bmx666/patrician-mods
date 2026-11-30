//! Renderer failures with their `HRESULT` values (spec/ddraw.md §4).

/// A failed renderer operation; [`Error::hresult`] gives the value the C++ renderer returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// `E_INVALIDARG`.
    InvalidArg,
    /// `E_FAIL`.
    Fail,
    /// `E_NOTIMPL`: a source layout the renderer does not handle.
    NotImpl,
    /// `E_OUTOFMEMORY`.
    OutOfMemory,
    /// `HRESULT_FROM_WIN32(code)`.
    Win32(u32),
    /// A failure `HRESULT` of a system call, passed on unchanged.
    Hresult(i32),
}

impl Error {
    pub fn hresult(self) -> i32 {
        let value = match self {
            Self::InvalidArg => 0x8007_0057,
            Self::Fail => 0x8000_4005,
            Self::NotImpl => 0x8000_4001,
            Self::OutOfMemory => 0x8007_000e,
            Self::Win32(code) if code as i32 <= 0 => code,
            Self::Win32(code) => (code & 0xffff) | 0x8007_0000,
            Self::Hresult(result) => result as u32,
        };
        value as i32
    }
}

/// A zero-filled buffer of `len` bytes; [`Error::OutOfMemory`] instead of an abort when it cannot be allocated.
pub(crate) fn zeroed(len: u64) -> Result<Vec<u8>, Error> {
    let len = usize::try_from(len).map_err(|_| Error::OutOfMemory)?;
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(len).map_err(|_| Error::OutOfMemory)?;
    buffer.resize(len, 0);
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hresult_values() {
        assert_eq!(Error::InvalidArg.hresult() as u32, 0x8007_0057);
        assert_eq!(Error::Fail.hresult() as u32, 0x8000_4005);
        assert_eq!(Error::NotImpl.hresult() as u32, 0x8000_4001);
        assert_eq!(Error::OutOfMemory.hresult() as u32, 0x8007_000e);
        assert_eq!(Error::Win32(127).hresult() as u32, 0x8007_007f);
        assert_eq!(Error::Win32(0).hresult(), 0);
        assert_eq!(Error::Hresult(-2005270523).hresult() as u32, 0x887a_0005);
    }

    #[test]
    fn zeroed_buffer() {
        assert_eq!(zeroed(3), Ok(vec![0, 0, 0]));
        assert_eq!(zeroed(u64::MAX), Err(Error::OutOfMemory));
    }
}
