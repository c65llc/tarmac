// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 C65 LLC

//! Desktop shell code shared by the uijig apps (Starboard, Gantry and
//! Airframe). Each module takes what differs between the apps (the app's
//! name, its menu wording, its releases page) as a value, so an app keeps
//! only a few lines of its own.

pub mod git_access;
pub mod history;
pub mod kept;
pub mod menu;
pub mod project_git;
pub mod relocate;
pub mod update;
