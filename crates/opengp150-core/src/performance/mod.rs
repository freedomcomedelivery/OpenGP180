// SPDX-License-Identifier: GPL-3.0-only
//! Optional three-switch controller, local views and D5 exchange format.
//! This layer accepts logical events, LCD sinks, storage callbacks and
//! telemetry. Neither the controller nor its host tests touch registers.
//! The full editor, effects, live presets and MIDI transport are shared
//! with the GP-150. This profile uses those APIs for the three physical switches.
pub mod bank;
pub mod player;
pub mod remote;
pub mod ui;
pub mod legacy;
pub mod rig;
