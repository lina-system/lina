// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::BTreeSet;

use super::message::{RoomId, RoomKey, SourceId};

/// What the owner leaves out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exclusion {
    Source(SourceId),
    Room(RoomKey),
}

/// Every connected source and room is allowed unless the owner excluded it.
/// Collection and every read ask the same policy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelExclusionPolicy {
    sources: BTreeSet<SourceId>,
    rooms: BTreeSet<RoomKey>,
}

impl ChannelExclusionPolicy {
    /// Returns whether this changed the policy.
    pub fn exclude(&mut self, exclusion: Exclusion) -> bool {
        match exclusion {
            Exclusion::Source(source) => self.sources.insert(source),
            Exclusion::Room(room) => self.rooms.insert(room),
        }
    }

    /// Takes back one exclusion. A room stays out while its source is excluded.
    pub fn include(&mut self, exclusion: &Exclusion) -> bool {
        match exclusion {
            Exclusion::Source(source) => self.sources.remove(source),
            Exclusion::Room(room) => self.rooms.remove(room),
        }
    }

    pub fn allows_source(&self, source: &SourceId) -> bool {
        !self.sources.contains(source)
    }

    pub fn allows(&self, room: &RoomKey) -> bool {
        self.allows_source(&room.source) && !self.rooms.contains(room)
    }

    /// Whole sources first, then rooms.
    pub fn exclusions(&self) -> impl Iterator<Item = Exclusion> {
        let sources = self.sources.iter().cloned().map(Exclusion::Source);
        sources.chain(self.rooms.iter().cloned().map(Exclusion::Room))
    }

    /// The excluded rooms of one source.
    pub fn rooms_of(&self, source: &SourceId) -> impl Iterator<Item = &RoomId> {
        self.rooms
            .iter()
            .filter(move |room| room.source == *source)
            .map(|room| &room.room)
    }
}
