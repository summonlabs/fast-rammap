//! Fast RAMMap: shows how Windows is using physical memory.
//!
//! `sys` holds every call into Windows and is the only place `unsafe` is allowed. `memory` reads
//! and counts pages, `view` turns the result into tables of text, and `ui` is the window.

#![deny(unsafe_code)]

mod memory;
mod parallel;
#[allow(unsafe_code)]
mod sys;
pub mod ui;
mod view;
