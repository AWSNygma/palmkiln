//! Plays the scripts in `tests/replays` and compares what they show with `*.expected`.
//! Record another with `PK_RECORD=examples/hello/tests/replays/name.txt cargo run -p hello`.
#![cfg(target_os = "macos")]

palmkiln::replay_tests!("tests/replays", hello::Hello::new(), palmkiln::replay::Replays { config: hello::CONFIG, ..Default::default() });
