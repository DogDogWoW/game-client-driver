use std::ptr;
use windows_sys::Win32::System::{
    Diagnostics::Debug::ReadProcessMemory, LibraryLoader::GetModuleHandleW,
    Threading::GetCurrentProcess,
};

pub(crate) fn image() -> Option<usize> {
    let base = unsafe { GetModuleHandleW(ptr::null()) } as usize;
    (base != 0).then_some(base)
}

pub(crate) fn read<const N: usize>(address: usize) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    read_into(address, &mut bytes).then_some(bytes)
}

pub(crate) fn read_into(address: usize, bytes: &mut [u8]) -> bool {
    let mut length = 0;
    let result = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const _,
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            &mut length,
        )
    };
    result != 0 && length == bytes.len()
}

pub(crate) fn pointer(address: usize) -> Option<usize> {
    read(address)
        .map(usize::from_le_bytes)
        .filter(|value| *value != 0)
}
