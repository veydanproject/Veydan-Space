# messenger-stand

The audit stand of the messenger. A program, not a test suite: it starts
real `MessengerRuntime`s against a relay on the loopback, puts a proxy with
fault knobs between each of them and the relay, runs named scenarios
("probes"), checks what they expect and writes a report a machine reads.
Nothing is guessed and nothing leaves the machine: a device never chooses
the project's servers, so no manifest, bridge or push server is asked.

A probe that reproduces a finding of the backend audit fails while the
finding stands and passes once it is fixed, so a red row is expected until
then; the stand's own smoke (`smoke_dm`) must always pass, or the stand is
broken.

## Running

```
make stand                                   # every probe, release build
cargo run --manifest-path crates/messenger/Cargo.toml -p messenger-stand -- all
cargo run … -p messenger-stand -- run smoke_dm [other_probe …]
cargo run … -p messenger-stand -- list
```

Flags: `--report <path>` (default `target/stand-report.json`, relative to
where it is run) and `--keep-data` (the folders of the devices stay on disk
and the report names them). Source `scripts/build-env.sh` first, as for
every cargo command of the repository. The exit code is 1 when a probe
failed, 2 for a wrong command line.

On stdout:

```
probe                        ref        result        ms   notes
smoke_dm                     harness    PASS         819   a->b 1, b->a 1, reconnects 1
some_probe                   B-3        FAIL       30412   resubscribed 0
    └ at «b receives after the CLOSED»: timed out after 30000 ms waiting for: b: the second text
```

The JSON has, for each probe: `name`, `audit_ref`, `outcome`
(`pass`/`fail`/`skip`), `reason`, `failed_at` (the step under way),
`duration_ms`, `steps` (name, start, duration), `notes`, and the counters of
each device's proxy at the end.

## The pieces

- `Stand` (src/lib.rs): one per probe, made fresh by the runner, with a
  relay of its own. `stand.device(name, &keys)` makes a device behind a new
  proxy, started and connected; `stand.device_with(name, &keys, |proxy| …)`
  the same with the knobs of its proxy turned before the runtime starts (a
  relay muted from the first frame); `stand.relay()` is the relay;
  `stand.proxy(name)` a device's proxy.
- `StandRelay` (src/relay.rs): nostr-sdk's local relay over an in-memory
  database the stand holds as well. `events(filter)`, `delete(filter)`,
  `count(kind)`, `publish(event)` (an event made by the probe, e.g. a
  backdated one, stored and sent to the live subscriptions), `local()`.
  `delete` is what the term of a relay does (eu-2 deletes kind 9 after 7
  days): later REQs no longer return the event, and the same event published
  again is taken again. What was already sent to a live subscription stays
  sent. The relay keeps the defaults of the relay of the tests, among them a
  limit of 60 events a minute per connection; a probe that needs another
  relay builds its stand's relay with `StandRelay::start_with`.
- `Proxy` (src/proxy.rs): one per device, on `127.0.0.1:<free port>`; each
  connection of the device gets its own connection to the relay.
- `Device` (src/device.rs): a runtime in a folder of its own whose one relay
  is its proxy, on a tokio runtime of its own, with the beat of the host
  (`net_beating` every 2 s, as the app does).

### Device

```rust
stand.device("a", &keys).await -> Result<Device, String>   // new folder, new vault
stand.device_with("a", &keys, |p| p.mute(true)).await      // knobs set before the start
d.rt() -> &MessengerRuntime          // every call of the runtime
d.store() -> &messenger_store::Store
d.name(), d.keys(), d.pubkey_hex(), d.proxy(), d.dir(), d.starts()
d.restart().await -> Result<(), String>            // clean shutdown, start again
d.kill_and_restart().await -> Result<(), String>   // dropped without shutdown
d.stop().await                                     // clean shutdown, not started again…
                                                   // …until a later `restart()`
d.wait_until(what, timeout, || async { … bool }).await -> Result<(), String>
d.wait_connected(timeout).await
d.messages_with(peer_hex).await -> Vec<MessageView>   // the home chat, oldest first
d.texts_with(peer_hex).await -> Vec<String>
d.ui_events() -> broadcast::Receiver<UiEvent>         // from now on
d.ui_log() -> Vec<UiEvent>, d.ui_seen(name) -> usize  // since the device was made
```

Two devices of one key are one account on two phones: each has its own
folder and vault. A restart keeps the folder and the vault: the same device.
A device the probe drops is killed.

### Proxy knobs

All transparent by default, all on `&self`, settable at any moment; they
act on the open connections and the later ones.

| knob | what it does |
|---|---|
| `mute(bool)`, `mute_for(Duration)` | swallow every frame relay→device; the socket stays open, device→relay still goes |
| `delay(Duration)` | hold frames relay→device back by that much, order kept |
| `drop_frames(Direction, Box<dyn Fn(&str) -> bool + Send + Sync>)` | drop every frame that way whose text the predicate takes |
| `drop_once(Direction, pred)` | the same, for the next match only |
| `drop_event_id(id)` | every EVENT relay→device carrying that event |
| `drop_next_event_of_kind(kind)` | the next EVENT relay→device of that kind |
| `drop_events_of_kind_older_than(kind, created_at)` | every EVENT relay→device of that kind made before then: the term of a relay seen from the device, the relay untouched |
| `clear_rules()` | forget every drop rule |
| `inject_to_client(text)` | a frame to the device as if from the relay (`["CLOSED","<sub>","error: …"]`); returns the connections reached |
| `inject_to_relay(text)` | a frame to the relay as if from the device (`["CLOSE","<sub>"]`: the relay really stops it) |
| `close_all(code)` | close every connection with that code towards the device (1013 …): the relay's word |
| `cut_all()` | drop the TCP connections of every connection, both sides, with no close frame: a link that dropped (the device reads an error or the end of its stream) |
| `subscriptions()` | the REQs seen: `conn`, `id`, `filters` (JSON array), `at_ms`, `closed`; `asks_kind(k)` |
| `counters()` | connections, frames each way, REQs, EVENTs relay→device and their bytes, dropped, muted, injected |
| `open_connections()` | connections open now |

`proxy::event_of(text)` reads the event out of an `EVENT` frame, for
predicates of your own. `Direction::ToRelay` is device→relay,
`Direction::ToClient` relay→device.

## Writing a probe

A probe is one file in `src/probes/`, a `mod` line and an entry of `all()`
in `src/probes/mod.rs`. Each runs on a fresh stand, with a time limit of
five minutes (a probe that needs longer says so in `time_limit`); a panic
is its failure, not the end of the run.

```rust
use crate::probe::{ensure, Log, Outcome, Probe};
use crate::Stand;
use async_trait::async_trait;

pub struct MyProbe;

#[async_trait]
impl Probe for MyProbe {
    fn name(&self) -> &str { "my_probe" }          // what `run` takes
    fn audit_ref(&self) -> &str { "B-3" }          // the finding it checks
    fn about(&self) -> &str { "one line for `list`" }
    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome {
        body(stand, log).await.into()              // Ok → Passed, Err(reason) → Failed
    }
}

async fn body(stand: &mut Stand, log: &mut Log) -> Result<(), String> {
    log.step("start");                             // each step ends where the next begins
    let a = stand.device("a", &nostr::key::Keys::generate()).await?;
    a.proxy().mute(true);
    log.note("muted", a.proxy().counters().muted); // any JSON value; shown in the table
    ensure(a.proxy().open_connections() > 0, "a lost its socket")?;
    Ok(())
}
```

`Outcome::Skipped(reason)` is for a probe that cannot run here, which is
neither a pass nor a fail. Keep the waits bounded (`wait_until` with a
timeout, never a bare sleep for a result) and say in the reason what was
seen, not only what was missing: the report is read without a debugger.

## Caveats

- `kill_and_restart` shuts the device's tokio runtime down without the
  runtime's own shutdown: the session, the pool of relays, the outbox and
  the beat end there, their sockets are dropped (a TCP close, no close
  frame), and the store is let go before the new start. A task spawned on
  the stand's runtime by a call the probe made through `rt()` is not on the
  device's runtime and may outlive the kill; in-flight work of such a task
  can still reach the store or the relay afterwards.
- Pings are answered at each hop by the websocket layer of the proxy and
  are not carried through, so a muted proxy still answers the device's
  pings: a relay that is connected but says nothing.
- A device runs the host's beat (`net_beat`) but not `net_watch` or the
  manifest refresher of the app: they serve the project's servers only.
