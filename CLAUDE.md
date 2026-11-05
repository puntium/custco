# custco

A custom Wayland compositor/shell in Rust, built with Smithay.

## INTENTS.md

`INTENTS.md` is the record of the user's decisions and stated wants, including a log of changes. Read it before starting work, and treat it as the source of truth for what the user wants.

- When the user states a decision or a want, add it to `INTENTS.md` in the same turn.
- When the user changes something, update "Current intents" so it reflects what's true now, and add a dated entry to "Change log" saying what changed.
- Only record what the user decided or said they want. Agent-made decisions never go in this file, including implementation choices, defaults, and recommendations the user hasn't explicitly adopted.
- If it's unclear whether the user decided something, leave it out or ask.
