# Car-control test vectors (contract v1, 2026-12-10)

These files are the normative test vectors of `docs/car-control.md` (section B.1a and the cases K names). Both
sides, Sentry Mate (`crates/carlink`) and the Sentry USB Pi, must produce the same `out` for every case. When a
vector and the spec disagree, that is a spec bug: raise it, and don't quietly match one side. Where v1 of the spec
leaves a point open, the vectors follow the reading listed under "Interpretations of v1" below; those are the
points to settle in v1.1.

All data is made up. The keys come from fixed 32-byte test seeds. The VIN `XP7YGCEK0RB000042` is not a real car.
Never use these seeds or secrets for anything real.

## Files

| File | Sections | What it covers |
|---|---|---|
| `fp.json` | B.1 | Key text (`smk1:`/`spk1:`), kid, fingerprint (8 groups of 4), refusals of a pasted key, weak (small-order) keys, non-canonical encodings (y >= p), points not on the curve |
| `hash.json` | B.1 | `vin_h`, `actor`, `idem` (with the exact bytes hashed) |
| `encoding.json` | B.1a, D.1, D.6, D.7, S.5 | Strict base64url, lowercase hex, upper-case ULIDs, car slugs, schedule item ids, car `sched_id` above 2^53, strict JSON (numbers, duplicate keys, BOM, surrogates, depth), which fields may be negative, the result and status schema edges, and what SM keeps of a result (`res_kept`) |
| `envelope.json` | D.1 to D.9 | `seal` for every message type; `open` refusals: outer object, type binding, kid, size caps (exactly at the cap and 1 byte over, per type), payload rules, and Ed25519 edge cases |
| `registry.json` | E.1 to E.4, S.3, D.3 | Every registry row as data, name classes (BLOCK, reserved, internal), and the args validator with tier, group, wake, Pi-only, Park-exempt, opening and `est_ms` |
| `park.json` | E.2, S.7 | The Park gate |
| `cc.json` | B.5, D.2 | TOTP (RFC 6238 SHA-1 secret, 6 digits), the car-code slot check (reuse, window, lockout), and the `cc` presence rule |
| `sched.json` | S.2 to S.4, B.1a | The `sched` message schema, `days` (bit 0 = Sunday, windows that cross midnight), the °F/°C deci rules, micro-degrees, `latlon_equal`, and the S.4 mirror action |
| `log.json` | D.8 | The hash chain, batch checks, and a signed log |
| `checks.json` | I.3 | The full I.3 check order on raw req envelopes, with drop/final/accept and whether seq is persisted |

## Format

Each file is one JSON object:

```
{
  "file": "envelope.json",
  "contract": "docs/car-control.md v1 2026-12-10",
  "sections": "...",
  "about": "what the ops in this file mean, in a few lines",
  "fixtures": { ... shared inputs (keys, state) ... },
  "cases": [ { "name": "...", "op": "open", "in": { ... }, "out": { ... } }, ... ]
}
```

To run a case, call your implementation of `op` with `in` and compare the result with `out`. Compare the whole
object: key order inside objects doesn't matter, but every key and value does. Case names are unique within a file
and are only labels. If `out` has a key your op doesn't produce yet (for example the informative `message`,
`field`/`why`, `hashed_hex` or `legacy_verify_accepts`), compare at least `result`/`code`/`gate`/`action` and every
byte-level value. The hex, base64 and envelope strings must always match exactly.

Byte inputs are given as `{"text": "..."}` (the UTF-8 bytes of the string) or `{"hex": "..."}` (raw bytes, used
for a BOM and invalid UTF-8).

### Keys and fixtures

| Name | Seed (hex) | Role |
|---|---|---|
| `sm` | `000102...1f` | Sentry Mate's signing key (signs `req`) |
| `pi` | `202122...3f` | The Pi's signing key (signs `res`, `status`, `log`, `sched`, `will`) |
| `sm2` | `404142...5f` | A second SM key (rotate-key, wrong-kid cases) |

The public keys and kids are in each file's `fixtures`. Ed25519 signing is deterministic (RFC 8032), so `seal`
outputs must match byte for byte. Other fixtures: actor secret `a0a1...bf`, car `c1`, and the RFC 6238 SHA-1 car-code
secret `3132333435363738393031323334353637383930` ("12345678901234567890").

### Ops

- **key_text** `{side, seed}` → `{pub, text, kid, fingerprint}`.
- **parse_key_text** `{expect: sm|pi, text}` → `{result, message, pub?}`. Codes: `ok`, `is_sm_key`, `is_pi_key`, `bad_prefix`, `bad_base64`, `bad_length`, `not_a_point`, `non_canonical_key`, `weak_key`. The text is taken exactly: no trimming, and the prefix is case-sensitive.
- **check_public** `{pub (hex)}` → `{result}`. Checks run in this order: `not_a_point`, `non_canonical_key` (the encoding is not what the point recompresses to), then `weak_key` (small order). The decoding is `curve25519-dalek`'s (`CompressedEdwardsY::decompress`), which both sides use through `ed25519-dalek`. One case depends on it: "identity with the sign bit set" (x = 0 with the sign bit 1). dalek decodes it to the identity, whose canonical encoding differs, so the answer is `non_canonical_key`; a decoder that follows RFC 8032 5.1.3 step 4 to the letter would answer `not_a_point`. Both are refusals; the vector records dalek's word.
- **vin_h / actor / idem**: the B.1 helpers. `hashed_hex`/`hmac_msg_hex` are the exact input bytes. `key_format_ok` says whether SM's HTTP layer accepts the Idempotency-Key.
- **b64url_decode / b64url_encode / hex_decode / ulid / car_slug / car_slug_of_id / item_id / sched_id**: the B.1a encodings.
- **json** `{text|hex}` → `ok` or `refused` + `code` (`bom`, `bad_utf8`, `bad_json`, `duplicate_key`, `bad_number`, `number_out_of_range`, `lone_surrogate`, `too_deep`, `not_object`). Depth: at most 127 levels, the top object counting as level 1. That is exactly where `serde_json::from_slice` with its default recursion limit stops (it refuses 128), so a Pi parsing with serde_json and then applying the other rules agrees; the generator checks serde_json on the 127/128/129 edges.
- **schema** `{t, payload}` → the D.6 to D.9 schema check of a payload (after the D.1 parse): `ok`, or `refused` + informative `field`/`why`. A refused payload is dropped whole.
- **res_kept** `{verb, payload}` → for a `res` that passed `schema`: `sched` (the `sched` object SM keeps, or `null`) and `before`/`after` after SM's D.6 filter. `verb` is the verb of the command the result answers (SM knows it from the `id`).
- **seal** `{signer, t, payload}` → `{message_hex` (`"sentrymate-cmd/v1/" + t` ‖ 0x00 ‖ payload), `sig`, `envelope`, `envelope_len}`.
- **open** `{t (the topic's type), pinned | pinned_pub + pinned_kid, envelope}` → `ok` + `payload`, or `drop` + `code` + `detail`. The checks run in this order, the first failure answering:
  1. `too_large` (the whole MQTT payload over the type's cap);
  2. `bad_outer` with detail `json` (not a strict JSON object), `keys` (not exactly `v`, `t`, `kid`, `p`, `sig`), `v` (not the integer 1), `type` (`t`, `kid`, `p` or `sig` not a string);
  3. `wrong_type` (`t` is not the topic's type);
  4. `wrong_kid` (`kid` is not the pinned signer's);
  5. `bad_outer` with detail `p` (not strict base64url), then `sig` (not strict base64url), then `sig_length` (not 64 bytes);
  6. `bad_signature` (`verify_strict` with the pinned key);
  7. `bad_payload` (detail: the `json` code of the payload bytes);
  8. `bad_version` (payload `v` not 1).
  Every vector has a single fault, but follow this order anyway.
- **verb / name / args**: the registry (E.3). `args` returns `bad_args` with an informative `field`/`why`; the Pi sends only `bad_args`. On `ok` it gives `tier`, `group`, `wake`, `pi_only`, `park_exempt`, `opening` and `est_ms` (D.3; `null` when no BLE send is made).
- **park** `{verb, args, bcs, drive}`: each read is `{"read":"ok","value":{...}}`, `{"read":"failed"}` or `{"read":"not_taken"}` → `{gate}`: `exempt`, `pass_asleep`, `pass`, `not_in_park`, `gear_unknown`, `precondition`.
- **totp / car_code / cc_rule**: B.5. `car_code` returns the slot after the check (`last_step`, `failures` as Pi ms, `locked_until_ms`). Compare the code in constant time and without stopping at the first matching step.
- **sched_message / days_active / days_to_protocol / f_from_dc / dc_from_f / micro_degrees / latlon_equal / mirror**: section S.
- **entry_hash / log_batch**: D.8. Issues are reported as `<issue>@<n>`.
- **i3** `{payload, envelope, state?, lookups?}`: the Pi's I.3 checks. `state` and `lookups` replace keys of `fixtures.state` / `fixtures.lookups`. `payload` is only for reading; the input is `envelope`. Out: `drop` + `check` (silent), `republish_cached`, `final` + `status` + `code` (sent as the only result), or `accept` + `tier` + `pi_only`. `persist_seq` is true when the seq check has passed, so last_seq is persisted before acting.

## Ed25519: what both sides must refuse

Verification is `ed25519-dalek` `verify_strict` with the pinned key. A key both sides pin must also pass
`check_public`. `envelope.json` (`ed25519:` cases) and `fp.json` cover each of these:

- one bit flipped in R, in S, or in the payload;
- a signature over another tag (res bytes shown as status, a req signed under the res tag, no tag at all);
- S + L and S with the top bits set (non-canonical S);
- small-order R (the identity) chosen so that the cofactorless equation holds: `legacy_verify_accepts: true` shows a plain verify would accept it, so only the small-order R check refuses it;
- R = the identity encoded as y = p + 1. This R is small order too, so the case overlaps the one above; a large-order non-canonical R needs no vector, because every library refuses it by comparing the recompressed R with the bytes;
- weak pinned keys, one case for each of the 8 small-order keys, each isolating the check on the public key A: R = [r]B (canonical, large order) and S = r, with r searched until k = H(R ‖ A ‖ M) mod L is a multiple of the key's order, so [k]A is the identity and the equation holds for that message. `legacy_verify_accepts: true` on each proves that only the weak-key check refuses it;
- the same for a non-canonical pinned key (the identity encoded as y = p + 1);
- an all-zero signature.

`legacy_verify_accepts` is informative only and records what a non-strict verify (`ed25519-dalek` `verify`) would
answer. Don't implement anything that accepts those cases.

## Interpretations of v1

The vectors follow these readings where v1 is silent or unclear. Each is a point for the v1.1 clarification. If
the Pi team reads one differently, raise it in `docs/car-control-questions.md` rather than diverging.

**Encoding and envelope**

1. JSON depth: at most 127 levels (top object = 1), matching serde_json's default limit; deeper is `too_deep`.
2. Unknown keys: ignored at the top level of every payload and inside known nested objects (status `vehicle`, `bcs`, `session`, `warmup`; sched `car_read`). Refused inside `args` (`bad_args`), inside sched items, and in `cc` (exactly `slot` and `code`). The outer envelope has exactly its 5 keys. A `null` value counts as absent everywhere except in result `before`/`after` (D.1).
3. Key text is parsed exactly as given (no trimming, case-sensitive prefix); refusal order `not_a_point`, `non_canonical_key`, `weak_key`.
4. `vin_h` input: trim ASCII whitespace, upper-case, then exactly 17 ASCII letters or digits, else `bad_vin`.
5. ULIDs: only the D.5 regex; the first character is not limited to 0..7.
6. `sched-<n>` actor: 1 ≤ n ≤ u64 max; `sched-0` is refused.

**Results and status (D.6, D.7, S.5)**

7. An `accepted` result carrying any final-only key (`took_ms`, `woke`, `attempts`, `before`, `after`, `log_n`) is refused whole. A final needs `took_ms`, `woke`, `attempts`, `log_n ≥ 1` and `before`/`after` objects.
8. `before`/`after` values: bool, null, a short enum string, or an integer 0..=2^53−1 (these fields are not on D.1's list of fields that may be negative). Anything else, a negative integer included, is dropped by SM's filter; the result itself is not refused.
9. Result `sched`: checked and kept only on `done`, and on `refused` with `changed_on_pi`, of the S verbs (`sched-add`, `sched-edit`, `sched-delete`, `warmup-set`). There `ver ≥ 1` (S.2), `item` is an item id, and `read_back` may only be `false` and only on `done`. On every other result (`accepted` included) and for every other verb it is ignored without being checked: never a refusal, always dropped.
10. Status `allow` may hold only the 9 group names a Pi switch turns on (I.7): `security`, `access`, `charging`, `comfort`, `schedules`, `alerts`, `media`, `software`, `admin`. `basic`, `system`, `internal` or anything else refuses the status.
11. Status `warmup.how` is required while `state` is `heating` and refused in any other state (S.5 "absent otherwise").
12. Status: every `vehicle` value may be `null`; `gear_age_ms` only with `gear`; `doors_open` ≤ 15; `car_code_slots` ≤ 16; `version` at most 32 characters.

**Commands (I.3, E, B.5)**

13. Bad fields needed before the id-cache step (`v`, `car`, `vin_h`, `id`, `seq`) are a silent drop (`checks.json` `check`: `wrong_car`, `wrong_vin_h`, `bad_id`, `bad_seq`). Every other bad field is checked at its own I.3 step and answers `bad_args`: a missing `issued_ms`, `tier` outside 0..=2, a `tier` above the verb's, a malformed `cc`, a `verb` that is not a string.
14. I.3 order: envelope; car; vin_h; id and seq format; id cache (`republish_cached`, or a restart = `failed`/`internal`); seq replay (drop); `clock_unsynced`; `clock_skew` (> 5000 ms ahead); `expired` (now > deadline; now = deadline passes); verb name (`blocked_verb`, or `unknown_verb` for reserved, internal, unknown or unsupported); window (0 < deadline − issued ≤ the verb's window, else `bad_args`); actor; idem (absent exactly when the actor is `sys`); args; tier (`tier_too_low`); `cc` presence; `control_off`; `group_off`; car code; `rate_limited`; `duplicate_of:<id>`; `busy` (Pi-only verbs are busy only when the schedule-store queue is full; `cancel`, `ping`, `log-sync` never). seq is persisted for every outcome after the replay check.
15. `wake` is refused `group_off` when the only group on is `schedules` (E.4: `schedules` never implies `basic`).
16. `cc`: on a T0/T1 verb it is `bad_args`. On a T2 verb a `cc` is always verified, even with the Pi's switch off; a T2 verb without `cc` is `car_code_needed` only when the switch is on.
17. Car code: ±1 step; the accepted step must be greater than the slot's `last_step`, and the greatest matching step wins; a reused step is a failure; a failure exactly 900 s old no longer counts; the 5th failure within 15 min locks the slot for 15 min (that answer is still `car_code_wrong`, and the failures are cleared); attempts while locked are not counted; the slot unlocks once now ≥ `locked_until`; an unknown slot is `car_code_wrong` and is not counted.
18. Park gate: a failed or missing BCS read is `gear_unknown`; a gear other than P/R/N/D (SNA, invalid, none) passes only if speed is absent or 0 and `user_present` is exactly false; P passes at any speed; media verbs while asleep are `precondition`; remote-start needs `locked` true and `user_present` false, checked after the gate; Pi-only cases, system verbs and `wake` are exempt; freshness of the reads is the caller's job.
19. Tier, group and wake by args: tonneau stop 0, close 1, open 2; sunroof close is T0 in `comfort`, vent/open T2 in `access`; climate-keeper `dog` is T1; `sched-edit` with `enabled:false` is T1; `sched-delete` is T1; `warmup-set` with `on:false` is T1. `battery_heat` items and `warmup-set` never wake, are Pi-only and are Park-exempt.
20. Args: `volume` takes exactly one of `abs_x10` or `delta`, and `delta` is ±1; `cancel` takes exactly one of `ids` (1..=32, duplicates allowed) or `all:true`; `rotate-key`'s `new_kid` must equal kid(`new_pub`); `key-add` needs an uncompressed P-256 point on the curve.
21. Internal rows `charge-schedule-add` / `precondition-schedule-add` take exactly the E.3 args: no `name` (E.3 lists none, although S.3 items carry one). Open point: whether the Pi writes an S.3 item's `name` to the car, and through which arg.
22. `est_ms` (D.3) is per verb: 3000 for VCSEC verbs (wake `none`, and `wake` itself), 5000 for infotainment verbs (wake `if-asleep`, and the media verbs, which E.1 lists with wake `none` but which need the infotainment session); `null` for system verbs and Pi-only cases. The wake sent before an infotainment verb uses that verb's 5000.

**Names and NFC**

23. E.3 and S.3 count names "after NFC". Neither side's crate set has an NFC library approved (adding one is a new dependency), so this crate counts scalar values as sent, and SM always sends names in NFC, where the two counts agree. The vectors only use names whose count is the same before and after NFC. Open point for v1.1: whether the Pi normalises (and counts) or refuses text that is not in NFC. Refused: Cc, Cf (Unicode 16.0 list), U+2028, U+2029, and all-whitespace names. Leading and trailing spaces are allowed.

**Schedules (S)**

24. `sched-add` and `sched-edit` carry the type's full field set (no partial edits). Charge items need at least one of `start`/`end`, and `start ≠ end`; `battery_heat` needs both. `sched-delete` accepts only `ch-`, `pc-` and `bh-` items.
25. `sched` message: `tz` always required; `car_read` present exactly when `shared` is true, with `ok_ms` absent only when its state is `never`; `unaddressable` absent rather than 0; at most 64 items, unique and strictly in S.2 order (charge ids numerically), at most 16 `battery_heat` and exactly one `wu`; each item's `ver` is 1..=the list `ver`.
26. S.4 mirror: an `n` not above the last one is dropped; a higher `ver` replaces the mirror; the same `ver` with identical content is accepted; the same `ver` with other content, or a lower `ver`, is a conflict; with no mirror stored, the same `n` and `ver` as the last received is accepted (rebuild from the retained copy).
27. `days_to_protocol` is the identity (bit 0 = Sunday). **The Pi team must confirm this against vehicle-command's `days_of_week` before shipping**; if it differs, the vectors change. A window that crosses midnight belongs to the day it starts on.
28. Temperatures: conversions round half away from zero (dc −225 → −9 °F → −228 dc). A field the user did not touch is resent with its original dc value.
29. Coordinates: micro-degrees = the f32 widened to f64, × 1e6, rounded half away from zero (1/128 → 7813); two values are equal within 20 micro-degrees, inclusive.
30. Log: a batch has 1..=20 entries; entry 1's `prev` is 64 zeros; the hash covers the exact line bytes, so a re-serialised entry breaks the chain at the next entry.
31. Not in this crate: SM's own `amps` maximum for `set-charging-amps` (the car's live maximum, or 48 when unknown). The validator here is the Pi range 1..=80; SM's tighter limit is server work (J.5).

## Regenerating

The files are written by `crates/carlink/tests/vectors.rs`. Run
`CARLINK_REGEN=1 cargo test -p carlink -- --ignored regenerate` to rewrite them; without `CARLINK_REGEN=1` the test
does nothing, so a run with `--include-ignored` never rewrites the files. A normal `cargo test -p carlink` fails if
the files differ from what the code produces, and runs every case again from its `in`. Where the spec states an
answer, the generator also asserts it, so a regeneration can't write a wrong answer into a file without failing.
