//! Linux side of `lab/l2-startup` (see its README):
//!
//! ```text
//! l2-startup h1 poll|wake   post an inadmissible request, then start normally and watch it
//! l2-startup h2             start normally, once proc0's first `enable` has timed out
//! l2-startup h5             a new and an old handle at each held epoch step
//! l2-startup kill-starter   mark the starter's owner word DIRTY and die before posting
//! l2-startup kill-starter posted   the same after posting, before the doorbell
//! l2-startup join SECONDS   the normal IRQ start, timed
//! l2-startup join-posted SECONDS   the same, once RP1 was seen asleep on the posted request
//! l2-startup attach-dead tx|credit   commit a sleeping RP1's ticket and die before the doorbell
//! l2-startup attach tx|credit        the normal client after that
//! ```
//!
//! `lab/l2-startup/verify.py` judges the lines printed here. The writes that a product client
//! never makes go through [`page::Page`], a raw mapping of the link page.
mod attach;
mod epochs;
mod page;
mod starter;

use rp1_linux::{Error, PeerDown};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The run cannot show its case, whatever the product does.
#[derive(Debug)]
struct Missed(String);

impl std::fmt::Display for Missed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Missed {}

const USAGE: &str = "usage: l2-startup h1 poll|wake | h2 | h5 | kill-starter [posted] | join SECONDS | join-posted SECONDS | attach-dead tx|credit | attach tx|credit";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["h1", mode @ ("poll" | "wake")] => starter::bad_request(mode),
        ["h2"] => starter::after_timeout(),
        ["h5"] => epochs::run(),
        ["kill-starter"] => starter::kill(false),
        ["kill-starter", "posted"] => starter::kill(true),
        [row @ ("join" | "join-posted"), seconds] => match seconds.parse() {
            Ok(seconds @ 1..=60) if row == "join" => starter::join(seconds),
            Ok(seconds @ 1..=60) => starter::join_posted(seconds),
            _ => Err(USAGE.into()),
        },
        ["attach-dead", side] => side.parse().map_err(Into::into).and_then(attach::die),
        ["attach", side] => side.parse().map_err(Into::into).and_then(attach::open),
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let marker = if error.is::<Missed>() {
                "L2_MISSED"
            } else {
                "L2_ERROR"
            };
            println!("{marker} {error}");
            ExitCode::FAILURE
        }
    }
}

/// A `wait_ready` result as one word.
fn outcome(result: &rp1_linux::Result<u32>) -> String {
    match result {
        Ok(generation) => format!("Ok({generation})"),
        Err(Error::PeerDown(PeerDown::Restarted)) => "Restarted".into(),
        Err(error) => format!("{error:?}").replace(char::is_whitespace, ""),
    }
}

#[test]
fn outcomes_are_one_word() {
    assert_eq!(outcome(&Ok(2)), "Ok(2)");
    let restarted = Err(Error::PeerDown(PeerDown::Restarted));
    assert_eq!(outcome(&restarted), "Restarted");
    assert_eq!(outcome(&Err(Error::TakeoverUnproven)), "TakeoverUnproven");
    let other = outcome(&Err(Error::PeerDown(PeerDown::LinkDown)));
    assert_eq!(other, "PeerDown(LinkDown)");
}
