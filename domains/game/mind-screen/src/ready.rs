//! Minds to start from.

/// Their names, what they are for, and the files.
pub const READY_MADE: [(&str, &str, &str); 5] = [
    (
        "Guard",
        "Goes around, chases whom it sees, and searches where they were last",
        include_str!("ready/guard.bsmind"),
    ),
    (
        "Fighter",
        "Keeps to cover, comes out to strike, and flees when it is hurt",
        include_str!("ready/fighter.bsmind"),
    ),
    (
        "Shy Animal",
        "Wanders and grazes, and runs from whoever comes near",
        include_str!("ready/animal.bsmind"),
    ),
    (
        "Companion",
        "Stays near its friend and turns to what they look at",
        include_str!("ready/companion.bsmind"),
    ),
    (
        "Passer-By",
        "Walks from place to place and stands around",
        include_str!("ready/passer_by.bsmind"),
    ),
];

#[cfg(test)]
mod tests {
    use super::READY_MADE;
    use minds::MindDef;

    #[test]
    fn they_can_be_read_and_are_written_the_same() {
        for (name, _, text) in READY_MADE {
            let mind = MindDef::from_json(text).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(mind.to_json().unwrap().trim(), text.trim(), "{name}");
        }
    }
}
