#![cfg(any(test, all(windows, target_arch = "x86")))]

mod driver;
mod inventory;
mod modules;
mod readback;

#[cfg(all(windows, target_arch = "x86"))]
mod native;
#[cfg(all(windows, target_arch = "x86"))]
mod plugin;
#[cfg(all(windows, target_arch = "x86"))]
mod window_thread;

#[cfg(test)]
mod tests;
