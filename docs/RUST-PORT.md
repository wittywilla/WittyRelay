# The Rust port of WittyRelay

WittyRelay 0.3 is Rust. It keeps the Go relay's wire protocols, environment variables, configuration file,
admin page and limits; the 24 Go files, `go.mod` and `go.sum` are gone. Rows REL-001..REL-056 are those of the
parity plan (`docs/plans/parity/tuner-couch-relay.md`, "WittyRelay").

Tests: `cargo test` (unit tests in `src/`, `tests/relay.rs` over real QUIC and TCP with a rust-libp2p
client, `tests/cli.rs` on the built binary), and `e2e/` (Playwright) for the admin page.

## Rows

"Done": every Go test of the row has a Rust test with the same inputs and expectations. "Partial": see the note.

| Row | Rust test | State |
|---|---|---|
| REL-001 run, setup token, SIGTERM stop | `tests/cli.rs::it_stops_within_five_seconds_of_sigterm`, `it_says_the_setup_token_until_a_password_is_set` | done on Unix. On Windows the relay now also stops on Ctrl-Break, the console closing, logoff and shutdown (`wait_for_signal`); no test sends those (it needs a console and `unsafe`, which the crate forbids), so Windows is **partial** |
| REL-002 `key` | `cli::key_prints_24_random_bytes_as_base64url`, `config::the_example_placeholder_key_is_refused` | done |
| REL-003 `id` | `cli::id_creates_the_identity_once_and_repeats_it` | done |
| REL-004 `health` | `cli::health_fails_when_nothing_listens`, `relay::relay_info_and_the_http_port` | done |
| REL-005 `admin-password` | `cli::admin_password_needs_ten_characters`, `admin::tests::password_hash` | done |
| REL-006/007 version, help | `cli::version_and_help_in_every_spelling` | done |
| REL-008 transport QUIC + TCP | `relay::the_relay_is_reachable_over_quic_too`, `relay::the_relay_sees_only_ciphertext` | done |
| REL-009 register protocol | `relay::only_registered_servers_and_their_devices`, `registry::register_accepts_only_what_it_should`, `registry::devices_are_filtered_to_ed25519_peer_ids`, `relay::a_bad_registration_is_answered_bad`, `relay::a_slow_registration_is_cut_off`, `registry::registration_names_are_cleaned`, fuzz `registry` proptest | done |
| REL-010 relay-info | `relay::relay_info_and_the_http_port`, `relay::health_is_told_with_the_offer`, `protocol::fuzz_read_message_never_panics` | done |
| REL-011 relay protocol, pacing, caps | `relay::speed_is_limited_per_connection`, `circuit::pace::a_bucket_lets_a_quarter_second_through_then_paces`, `copy_future::*` | done; height/data/minutes enforced by the forked circuit code, covered by `copy_future::quickcheck`, `max_circuit_duration` |
| REL-012 access | `relay::open_access_still_needs_registration` | done |
| REL-013 keys | `config::secrets_come_from_files`, `config::the_example_placeholder_key_is_refused`, `relay::wrong_keys_dont_fill_the_server_table` | done |
| REL-014..016, 018 limits | `config::resource_limits_follow_the_configuration`, `relay::registrations_are_limited`, `health::ipv6_connections_count_by_56` | done (defaults checked in `config_from_the_environment_wins_and_is_checked`) |
| REL-017 registrations per minute | `relay::registrations_are_limited` | done |
| REL-019 TTL | `registry::registrations_expire`, `config::go_durations_are_read_and_written` | done |
| REL-020 memory | `config::resource_limits_follow_the_configuration`, `guard::tests::a_relay_past_its_memory_limit_takes_no_new_connections`, admin `status_shows_health_connections_and_network_limits` | done: Go set a soft limit on its garbage collector; Rust has none, so the limit is held at the door: past it (resident memory) new connections are refused, and the status page says "used of limit". Also sizes nothing else |
| REL-021..023 speed, height, data, minutes | `config::admin_settings_are_checked_and_read_from_the_environment` | done (Go had no test for 022/023; ranges now tested) |
| REL-024, 025 name, note, listen, announce | `config::config_from_the_environment_wins_and_is_checked`, `config::host_port_splitting` | done |
| REL-026 health server | `relay::http_routes_follow_the_spec`, `relay::relay_info_and_the_http_port` | done |
| REL-027 metrics token | `relay::http_routes_follow_the_spec`, `config::secrets_come_from_files` | done |
| REL-028 health states, load | `health::health_load`, `health::meter`, `relay::busy_says_when_to_come_back`, `metrics::metrics_are_written_in_prometheus_text` | done |
| REL-029 network-use limits | `relay::network_use_counts_without_addresses`, `health::ipv6_network_counts_as_one` | done |
| REL-030 anonymous IDs | `relay::snapshot_hides_who_registered` | done |
| REL-031 log ring | `logring::the_log_ring_keeps_only_message_reason_and_error` | done |
| REL-032 log level | `config::config_from_the_environment_wins_and_is_checked` | done |
| REL-033, 034 data dir, config file, env wins | `settings::save_settings_*`, `config::config_from_the_environment_wins_and_is_checked`, `admin::tests::settings_file_read_only` | done |
| REL-035 admin host check | `admin::tests::host_check`, `public_endpoints`, `every_endpoint_needs_auth` | done |
| REL-036 setup | `admin::tests::setup` | done |
| REL-037 login | `admin::tests::login_and_rate_limit`, `login_only_where_the_cookie_will_be_kept`, `sessions_expire` | done |
| REL-038 status | `admin::tests::status_api`, `status_shows_health_connections_and_network_limits`, `formatting` | done |
| REL-039 health page | `admin::tests::the_health_page_says_what_the_relay_checks`, `status_shows_health_connections_and_network_limits`, e2e `health` | done (checks, addresses, ports, warnings in the last hour and ageing out, no secrets) |
| REL-040 connect page | `admin::tests::the_connect_page_walks_through_pointing_a_server_at_the_relay`, e2e `connect` | done (steps, ports to open, keys never shown, welcome note) |
| REL-041 settings page | `admin::tests::settings`, e2e bad and good values | done |
| REL-042 password change | `admin::tests::password_change_signs_out_others` | done |
| REL-043 root, assets, headers | `admin::tests::headers`, `no_secrets_on_any_page`, `public_endpoints` | done |
| REL-044 phones, dark mode | e2e only | done in e2e (not run in unit tests, as in Go) |
| REL-045 sample job | `admin::tests::the_sample_job_reads_the_counters_every_five_seconds_until_told_to_stop`, e2e status chart | done: tokio's paused clock, so no wall-clock wait: nothing before 5 s, one reading at 5 s, none made up after a stall, none after stop |
| REL-046 expiry job | `registry::registrations_expire` | done |
| REL-047 sweep, limiter | `admin::tests::sessions_expire`, `login_and_rate_limit` | done |
| REL-048 graceful stop | `cli::it_stops_within_five_seconds_of_sigterm` | done on Unix; Windows signals handled, not tested (see REL-001) |
| REL-049 image and compose | `scripts/docker-admin-check.sh` (CI `image` job) | not run locally (see below) |
| REL-050 example config | `config::the_example_config_file_is_read_and_its_placeholder_key_refused` | done |
| REL-051 fakeload | `examples/fakeload.rs` (built by `cargo clippy --all-targets`) | done, a Cargo example |
| REL-052 demo admin and fake status | `examples/uidemo.rs`, `src/admin/fake.rs` | done |
| REL-053 Playwright | `e2e/admin.spec.js` against `cargo run --example uidemo` | done: 11 of 11 pass locally (Chromium, macOS) |
| REL-054 fuzz | `protocol::fuzz_read_message_never_panics`, `config::fuzz_config_what_passes_the_check_is_sane`, `registry` proptest | done as proptest, not coverage-guided fuzzing |
| REL-055 CI, release, tag | `.github/workflows/` | done; see "Not proven" |
| REL-056 screenshots script | `scripts/screenshots.sh` | done (uses the fakeload example) |

## Measured

Idle RSS of the release build (`scripts/idle-memory.sh`: admin page on, no peers, 5 s after ready, macOS
arm64): 9.7 MiB. CI fails the Linux job above 25 MiB.

## Beyond Go

- **Zero idle wakeups.** Go ticked every 5 seconds in two places. Here nothing is armed while nothing is open: the bandwidth sampler runs only while a circuit is open (a circuit opening wakes it), and registrations are dropped at their own deadline, which is when the next one is due, not on a tick. `wittyrelay_timer_wakeups_total` counts each wakeup, and `scripts/idle-memory.sh` fails if it is not 0 after 10 idle seconds, or if the process switches context more than a handful of times (Linux). Tests: `service::tests::an_idle_relay_wakes_for_nothing`, `a_registration_is_dropped_at_its_deadline_and_then_nothing_runs`, `a_renewal_moves_the_deadline`, `bandwidth_is_read_only_while_a_circuit_is_open`, `admin::tests::the_sampler_sleeps_with_nothing_open`, `a_page_takes_a_reading_when_the_last_is_old` (all on tokio's paused clock, so the count is exact).
- **Limits change without a restart.** The settings page (and SIGHUP) apply speeds, height, data cap, duration, allowances and access lists to the running relay. New circuits get the new limits, open ones keep theirs. Tests: `circuit::pace::tests::new_speeds_reach_streams_made_after_not_those_open`, `registry::tests::new_limits_and_keys_apply_to_the_next_registration`, `tests/relay.rs` `limits_change_without_a_restart`, `admin::tests::a_change_made_by_hand_waits_for_a_reload`. Ports and addresses still need a restart.
- **Use per server, and a block button.** The status page lists, for each registered server, the circuits open and the bytes carried (and why it was last refused), under an anonymous per-run ID. Stop serving ends that server's circuits at once and refuses its registrations; Serve again undoes it. The list is kept in `blocked.json` in the data directory. Tests: `registry::tests::a_blocked_server_is_dropped_refused_and_counted_out`, `tests/relay.rs` `usage_is_kept_per_server_and_one_can_be_stopped`, `admin::tests::a_server_is_stopped_and_served_again_from_the_page`.

## Not proven

- Docker image build, `scripts/docker-admin-check.sh`, and the multi-arch build: no Docker daemon was used in
  this session; CI is the first run.
- Windows and the Linux CI legs: not run locally (see the Windows section).
- Wire compatibility is proven against the rust-libp2p 0.57 relay client and `libp2p-stream` in `tests/relay.rs`,
  not against a WittyMediaServer build.
- Speed, height, data cap and duration under load beyond the unit tests: no soak test. `fakeload` exists for it.
- Fuzzing is property testing with fixed case counts, not hours of coverage-guided fuzzing.
- The admin pages are minijinja templates rendered by the relay itself, not SDUI: the relay is a standalone server with no SDK, and its pages are not drawn by the SDK's renderer.

## Decisions

- **Forked relay in `src/circuit/`.** It is rust-libp2p's relay v2 (MIT, Protocol Labs; header kept, credited in
  NOTICE) with a pacer per connection and in total (`pace.rs`), a maximum height and data cap per circuit, a
  per-address circuit count, and admission by registration. The upstream `libp2p-relay` behaviour has no hooks
  for those: its limits are fixed counts and one duration and byte cap, and it cannot refuse a circuit by who is
  registered or slow one down. Protocol messages and stream handling are unchanged, so upstream clients work.
- **Own registration and info protocols** on `libp2p-stream`, with the Go framing (length-prefixed JSON, size
  checked before reading).
- **proptest instead of quickcheck** for the forked tests (one property-testing crate for the repo).
- **Static musl in Docker with cargo-zigbuild**, so both architectures cross-compile without emulation.
- **Style lints allowed** (`type_complexity`, `result_large_err`, `field_reassign_with_default`,
  `nonminimal_bool`): the forked code and the config struct trip them and changing either buys nothing.
- **`panic = "abort"`, LTO, strip**: small binary, low memory.
- **Admin templates** are minijinja files embedded with `include_str!`; no build step, as before.
- The version is 0.3.0 (the Go relay printed 0.2.0).

## Windows

CI runs fmt, clippy and the tests on `windows-latest`. Differences: no SIGTERM (the process stops on Ctrl-C and
the Docker image is Linux only); the SIGTERM test is `#[cfg(unix)]`; `scripts/idle-memory.sh` is Linux/macOS (CI
runs it on Linux). Paths in tests use `tempfile`. Run on Windows: `cargo test` after installing Rust 1.95.
