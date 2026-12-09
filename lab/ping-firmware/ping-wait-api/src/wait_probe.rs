//! Run the public waits after the control ring has acknowledged a probe command.
use crate::rp1;
use ping_protocol::commands;
use rp1_hal::timer::{self, Deadline, Timer, WaitContext};
use rp1_link::{RingRx, RingTx, WaitError, Waitable};

type Tx = RingTx<u32, rp1_link::notify::HostIrq>;
type Rx = RingRx<u32, rp1::WakeDoorbell1>;

#[rp1_rt::cold]
fn run(
    command: u32,
    ping: &mut rp1::link::Ping,
    channel: &mut Option<rp1::link::Channel>,
    reply: &mut Tx,
    context: &mut WaitContext<'_>,
) {
    let start = Timer::new().now();
    let end = Deadline::at(start + timer::Duration::from_ticks(10_000));
    let result = if command == commands::WAIT_RPC {
        let mut service = [ping as &mut dyn Waitable];
        rp1_link::wait_any(context, end, &mut service).map(|_| ())
    } else {
        let (mut tx, mut rx) = channel.take().expect("wait probe channel").split();
        let result = channel_wait(command, &mut tx, &mut rx, context, end, start);
        *channel = Some(rp1_link::generated::channel(tx, rx));
        result
    };
    let elapsed = (Timer::new().now() - start).ticks();
    let code = match result {
        Ok(()) => commands::WAIT_OK,
        Err(WaitError::Timer(timer::Error::Timeout)) => commands::WAIT_TIMEOUT,
        Err(WaitError::NotifyLost) => commands::WAIT_LOST,
        Err(_) => panic!("unexpected wait error"),
    };
    reply.send_slice(&[code, elapsed as u32]).unwrap();
}

fn channel_wait(
    command: u32,
    tx: &mut Tx,
    rx: &mut Rx,
    context: &mut WaitContext<'_>,
    end: Deadline,
    start: timer::Instant,
) -> Result<(), WaitError> {
    if command == commands::WAIT_RX {
        rx.wait(context, end)?;
        // The same live endpoint must also recognize the retained value on entry.
        rx.wait(context, end)?;
        // `assert!` rather than `assert_eq!`: the same check without the Debug formatting of
        // its operands, which this image has no shared SRAM left for.
        let received = rx.recv();
        assert!(
            received == Ok(Some(commands::WAIT_NONCE)),
            "wait probe: no retained value"
        );
        return Ok(());
    }
    if command == commands::WAIT_TX {
        tx.wait_writable(context, end)?;
        let expired = tx.send_until(&commands::WAIT_NONCE, context, Deadline::at(start));
        assert!(
            expired == Err(WaitError::Timer(timer::Error::Timeout)),
            "wait probe: an expired send did not time out"
        );
    }
    tx.send_until(&commands::WAIT_NONCE, context, end)
}

/// The `WAIT_*` commands on `dropped`.
pub struct Waits;
impl ping_firmware::wake::Extension for Waits {
    fn is_wait(&self, value: u32) -> bool {
        matches!(
            value,
            commands::WAIT_RPC | commands::WAIT_RX | commands::WAIT_TX | commands::WAIT_TX_DROP
        )
    }

    fn run_wait(
        &mut self,
        command: u32,
        ping: &mut rp1::link::Ping,
        channel: &mut Option<rp1::link::Channel>,
        reply: &mut Tx,
        context: &mut WaitContext<'_>,
    ) {
        run(command, ping, channel, reply, context);
    }
}
