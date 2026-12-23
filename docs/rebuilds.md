# Rebuilds: what starts them, and why

[← Back to the README](../README.md)

- [What starts a rebuild](#what-starts-a-rebuild)
- [The rules every rebuild follows](#the-rules-every-rebuild-follows)
- [Version changes](#version-changes)
- [Adding a version change](#adding-a-version-change)

The server keeps the raw inputs (CAN logs, their signatures, the APIs' samples, imported rows) and works out the
rest from them: drives, charges, states, visits, positions, battery and efficiency figures. When the way it works
something out changes, or a setting it depends on does, what was worked out is made again. This page lists every
thing that does that, how far each one reaches, and the server updates that changed how logs are read.

With *trimming old CAN logs* on (off by default), logs over 30 days old keep only the messages Sentry Mate can identify.
A rebuild from trimmed logs gives the same history: that is checked for each log before its old file goes. But what
was removed is gone: a later version that knows more messages finds them only in the logs that were not trimmed, and
keeps what it always read from the others. While a rebuild waits or runs, nothing of its car is trimmed.

## What starts a rebuild

| Trigger | What is worked out again | When it runs | Can it fire again needlessly? |
|---|---|---|---|
| **A server update that changed the decoding** (`decode-N`, `rules-N` or the DBC files, but for a signal no stored history is made of: see [below](#version-changes)) | A **full rebuild** of the cars whose history was made with the old decoding, beside the history in use | Planned once per version at the first look after the start, then waits a grace of 10 minutes (Settings → Server: **Start now**, **Tonight** or **Pause**) | No: planned once per version (`engine` / `full-auto`); a car's new version is noted only when its switch is done; a plain restart plans nothing; a restart in the middle carries the same run on; an update during a run takes the new cars into that run; one that failed is offered by a notice, not retried |
| **An update that changed the CAN log check** (`trust-N`) | Only the logs that **failed** their check under the older rules are checked again, per car key; those whose verdict changes are decoded again | Once per key, two minutes after the start | No: each key's new rules version is written with its results, all at once |
| **An admin's full rebuild** (Data health, Settings → Server) | A full rebuild of the car or of every car | At once | No: an ask while one runs joins that run (its cars added) |
| **A car a full rebuild left half switched** (it failed for good while it switched the car, on this server or an older one) | A full rebuild of that car, made whole from its stored data (cause `switch_unfinished`) | Planned by itself once, with the same grace, whatever other run ended since; offered until it is done | No: once per failed switch |
| **An admin's rebuild of a car or a period** (`POST /cars/{car}/rebuild`) | That car's drives, charges, states and visits from its logs | At once (refused while a full rebuild runs) | No: one job per car at a time. An admin's ask brings no change of its own, so one a rebuild under way covers is that one, whatever asked for it, and one a start carries on after a restart goes on where it is, what it made kept (made from the start where the last look at the car failed, its drives table was repaired and is not whole, or a full rebuild for a new version is owed); other asks meanwhile join one job after it |
| **The car's GPS layout** (`PUT /cars/{car}/gps-layout`) | **Positions only**: the logs whose positions came from the Screenmate's own GPS frames are decoded again; the others read the same whatever the layout and are left; a day of logs at a time, the windows they change rebuilt once per day ([below](#the-rules-every-rebuild-follows)) | After a 3 s settle | No: saves in a row are one job; noted on the car first, so a restart before it ran does it then; one set while a full rebuild runs is noted again at its switch and done after it (`a_gps_layout_set_during_a_full_rebuild_is_kept_at_its_switch`) |
| **The car's source order** (Settings → the car → Data sources) | **The inputs joined again**: every window built again from what is stored, nothing decoded again | After a 3 s settle | No: saves in a row are one job, the same as above |
| **The preferred CAN key of a car** | The car's history from its logs (each second's source follows the key) | After a 3 s settle | No: saves in a row are one job; noted on the car before the key is stored, so a server killed before it began does it at its next start. A key an older server stored, which noted nothing, is looked at once: in up to 16 days both keys recorded, oldest to newest, the stored seconds are compared with the logs of both, and the history is made again only where they are the other key's; where that can't be told, nothing is made again |
| **A CAN key given to another car** | The logs of that key are worked on for their new car; the old car's windows they were in are built again | At once | No: only that key's logs |
| **Imported rows moved between cars** (an import's lots placed, the start-up re-homing of an older import, another car's rows set aside) | Nothing: no logged history is worked out from imported rows, so it all stays as it is, at every moment; the charges shown over the rows' time without a cost get their place's price | — | — (servers before made the whole history of the cars again in place, which had it away for hours; one such rebuild under way or asked for as the server is updated is finished after the start, ids, purposes and costs kept) |
| **TeslaFi rows an older version read as UTC dated again** (once after the update: [Import](ui-api.md#import)) | Each car corrected, over its old times and new ones (cause `import_rezoned`) | After its correction | No: the pass is marked done once every car was looked at; a car cut off is carried on, never moved twice |
| **Live TeslaFi data read as UTC until its zone was set right** (looked for at the start, `crates/engine/src/live_shift.rs`; or asked for by an admin: `redate`) | The car, over the old times and the new ones | After its data was dated again | No: once per car, and only where its other data shows all of it before the moment to be hours early; a car a rebuild holds waits for it |
| **A log that arrives late, or is judged again** | The window of the timeline the log changes (back and forward to the nearest settled point) | As it arrives | No |
| **Start-up recovery** | Logs told of while the server was down, windows a crash left dirty, a rebuild a restart cut off (carried on, not started over, unless another was asked for meanwhile for a change it lacks, as a preferred key set while it ran: then the whole of both is made once more from the start, ids, purposes and costs kept; a rebuild of a period that begins while one cut off is still unfinished clears its own period alone, or all of both where that one had not finished clearing, and the rest of it is still carried on), a whole rebuild asked for and not begun (noted on each of its cars until it begins there, cause `asked_before_stop`; a cancelled one is not asked for again; one a full rebuild comes before, under way, queued, in its grace or still to be planned for a new version, is left to it: its switch settles it, and its end without one asks for it), a narrow rebuild asked for and not done | At the start: first of all (ahead of the look at the CAN keys no car claims and the listing of the fleet, which take seconds with many cars), over every car the fleet holds at once, the logs a stop or a crash left waiting in a car's queue that began in the last 5 minutes go back to that queue and show within seconds, and each car's stored Now goes to the open pages once (the same right after that look for each car that took a CAN key no car claimed, made for it or already there); then the cars are looked at one at a time, the most recently active first (seconds a car), which does the older logs and the rest | No: logs recorded the same way are never decoded again (a log handed back early that the look finds too is decoded once) |
| **Place changes** (a place moved, renamed, a price changed) | Nothing: places are matched when read; a charge keeps its cost once it ended, a price reaches past charges that have a cost only through **Reprice** | — | — |
| **Past charges without a cost** (imported, or ended before their place had a price) at a saved place whose price covers their day | **No history**: each gets that price as its kept cost (`crates/engine/src/place_costs.rs`); a typed cost, an invoice's, free Supercharging, an import's own and every cost kept already stay | In the background: at the start, after a place is saved, an import, a rebuild, a move of rows, a change of an overlap or of the free Supercharging days. A month's costs are kept in one write, the car held only for that | No: a charge with a cost is left as it is, so a run cut off goes on with the rest and a plain restart writes nothing. The same run mends what an older server left: a logged charge that grew, or was split by a late log, after its cost was kept is priced again, a place's cost over the energy added (its grid energy being worked out by now) or over a fraction of the charge is put over the whole at the prices it was kept at, and a cost or a drive's purpose kept by another month than its charge or drive starts in now, or under an id a rebuild took from it, goes to it. The last part of a split charge such a server left with the whole's cost is told by the parts before it, which have the whole's energy with it. A place whose import was killed before its price per minute was stored gets it (from the kept upload, where an older server left it at 0), and its charges that price. The kWh of a rate without a price per kWh, which older servers charged nothing though the place has a standard price, are charged at that price, once, where the kept cost is otherwise what the place's price of now gives. While a TeslaFi import reads a stretch again, the costs of its charges wait for them |
| **Names of rows with no place or address** (TeslaFi's import and the live rows keep no address; only TeslaMate's import does) | Nothing: worked out when read, never stored. A charge at no saved place and with no address of its own is named by the Supercharger its matched invoice names (`Tesla Supercharger, <site>`, as TeslaMate's names read; a site that says "Supercharger" already is used as it is), else by the offline town list ("Town, Region, CC", the nearest GeoNames town within 50 km); a drive's ends and a parked spell the same way (a spell after a charge by that charge's invoice too). Every row already stored is named the first time it is read after the update, and follows later invoice matches at once (the DC curve's kept answer is keyed on the invoices and the town list) | — | — (a stored address, the owner's or an import's, and a saved place always win; a TeslaFi re-import or its UTC repair loses nothing, since nothing is written) |
| **A server that reads Supercharger invoice PDFs better** (`PDF_READ` in `crates/engine/src/invoices.rs`: the first server that reads their tax, and each later one that reads more) | **No history**: every kept invoice PDF is read again for its subtotal, tax and total, so the costs of the charges matched to those sessions are the billed total with tax (worked out when read, never kept); then the places' prices from invoices are worked out again with it, and the ended charges whose kept cost is a place's invoice price (a `tariff` cost there on a day the invoice price is in force; never a typed cost, an invoice's own cost, or one at a typed price) are priced again at it, once | In the background, at the first run of the places' invoice prices after the start (the start queues one): the PDFs in batches of 50, each batch kept at once, then the charges | No: each session notes the reader version it was read with, so a restart in the middle carries on with the rest and a plain restart reads none; the charges are priced again once per reader version (`invoice-prices` / `taxed-costs`), only after every kept PDF is read, and the version is noted when every place is done (a charge priced again already is left as it is) |
| **Records of Tesla's stream stored as values of other things** (once per car after the update: an older server took a streaming record laid out otherwise as the car's position, battery % or range) | Only the windows around those seconds: the seconds are noted and left out whenever the samples are read, and the drives, charges, states, visits and positions there are built again (`crates/engine/src/stream_out.rs`). The stored samples are not changed, nothing is decoded again, and a car with none has nothing built. A record is bad when a value of it is one no car can have, or can't go with what `vehicle_data` (else TeslaFi or the CAN logs) said just before and after it; the values it left in the car's Now go too | In the background at the start. During a full rebuild the new history gets the same windows at its switch, never a second whole rebuild | No: marked done per car (`car/<id>/stream_checked`); one cut off is looked at again to the same end |
| **Gap filling, time zone, the car's other settings** | Nothing: worked out when read | — | — |
| **The missing-log scan** | Nothing: the cars are asked to send the logs again; each one that comes is decoded as it arrives | A while after the start, then once a day | — |
| **Compaction** | Nothing: values are packed as they are, never changed | When idle | — |
| **The background passes** (the long periods' day parts, the pack's day readings) | Only what is not kept yet (each day's part kept is read, not made again) | Once idle after the start, then now and then | No |

## The rules every rebuild follows

- **At most once per version.** A version-triggered full rebuild is planned once per version. The version a car's
  history was made with is written when its switch is done; a run cut off by a restart carries on where it was (one cut off by a kill or a power cut starts its car over: [a full rebuild](cars-and-bridge.md#when-the-history-is-wrong-a-full-rebuild)).
- **Never stacked.** One full rebuild at a time: an admin's ask while one runs, or a new version found while one runs,
  joins it. One rebuild job per car at a time: asks for a car whose job has not started join it; asks while it runs
  are one job after it.
- **Settled.** A rebuild a saved setting asks for waits 3 s (each later save moves that on), so a few saves in a row
  are one rebuild.
- **Narrow.** A change that only touches one thing rebuilds only that, and only for the car it is about: a GPS layout
  change decodes again only the logs whose positions it changes; a source order change joins the inputs again
  without decoding. Each narrow rebuild is proven to give the history a whole rebuild of the car gives
  (`crates/engine/tests/tesla_input.rs`: `a_gps_layout_change_rebuilds_positions_only`,
  `a_source_order_change_joins_the_inputs_again_as_a_whole_rebuild_would`), ids included.
- **Ids kept.** A drive or charge made again keeps the id it has in the history in use (the ids come from a row's
  start when it is first made and stay when a late log moves the start), so what points at it stays with it: a
  cost typed or kept, a drive's purpose and notes. A full rebuild, which makes the history from scratch beside the
  one in use, gives its rows those ids at the switch. A rebuild in place (a period, or all of a car) takes its rows out
  first: their ids and times are noted before they go (`car/<id>/cleared_rows`) and given back once every log is done,
  also after a cancel or a restart half way (`crates/engine/tests/rebuild_keeps.rs`). Servers before did not: what was
  typed on a charge or drive whose start had moved was left under an id no row has. The background run over all of a car
  (at every start, and after a rebuild) puts it back on the charge or drive that covers the second the id names, or
  begins so soon after it that the two would be one; a typed cost goes over a place's price; where the charge or drive
  has a typed cost or a purpose itself, that one stays, and the other is kept as it was. Of two typed costs that belong
  to one charge now, the one typed last is shown. The one shown taken off, the other does not take its place: it stays
  with the id it was typed under, for a charge or drive that has that id again.
- **The history built as the data came.** A full rebuild gives the history the car's logs and inputs gave as they
  came, ids included: a window is built from where an input's data begins (a rebuild in place too), and the
  switch keeps the car's first and newest data as the inputs moved them and gives it the Now of its new history
  (`crates/sentry-mate/src/window_batch.rs`: `a_full_rebuild_gives_the_history_built_as_the_data_came`,
  `a_full_rebuild_gives_the_car_the_now_of_its_new_history`;
  [docs/plans/performance.md](plans/performance.md#a-full-rebuild-gives-the-history-built-as-the-data-came)).
- **Said why.** Every rebuild carries its causes: the full rebuild's status and its notice name them (for a server
  update with a link to the change below), and Settings: Server and access shows the last rebuilds with their cause and how long
  they took.
- **Put off when you choose.** A new version's full rebuild starts after its grace by itself, unless an admin starts
  it now, puts it off until tonight (02:00, the server's time zone) or pauses it (its progress kept); any full
  rebuild can also be cancelled. A pause or "tonight" is of the cars still to do when it was chosen, and the car
  whose turn it is keeps its turn while it waits (its progress kept): a car asked for afterwards waits none of it of
  its own but waits for its turn behind it (queued), and an admin's ask for a paused car ends that car's wait alone
  (it goes when its turn comes), the others staying paused.
- **A GPS layout change goes a day at a time.** Its logs are decoded again one after the other, a day of them
  (UTC) at a time under the car's lock: their records, samples, newest values and firmware notes are held in
  memory and written at the day's end, and the windows they change are rebuilt once, instead of after each log. The
  same history and ids as a window per log (`crates/sentry-mate/src/window_batch.rs`:
  `a_gps_layout_change_by_day_gives_the_history_a_window_per_log_gives`). A live input of the car waits for the
  day's logs (a few seconds); a restart in the middle of a day finds that day as it was and the change still noted,
  and does it again ([docs/plans/performance.md](plans/performance.md#a-gps-layout-change-a-day-at-a-time)).
- **A rebuild goes before a GPS layout fit.** A fit (Data health's **Find GPS layout**, or `sentry-mate
  gps-layout` beside the server) reads and unpacks the same stored logs a rebuild decodes, and the rebuild is what
  the history waits for. So while a full rebuild or a rebuild job runs, the fit waits: between two of its days, or
  of its logs as it tells their progress (a few times a second), or before it tries the layouts, its phase and
  counts kept, its status saying why (`waiting`: "the full
  rebuild goes first (both read the same logs); this fit goes on from here once it ends"), and it goes on from
  there once no rebuild runs. A fit asked during a rebuild is never lost or refused, and a rebuild started during
  a fit never waits for it (the fit lets it go within a quarter of a second or so). A full rebuild put off, paused or waiting
  for tonight, and a job that has not started (it settles), take nothing, so a fit goes on meanwhile
  (`crates/web/tests/gps_fit.rs`: `a_fit_waits_while_a_full_rebuild_runs_and_goes_on_after`). Data health says what
  it waits for ("Waiting for the full rebuild to end"). Running, a fit reads its logs on the other cores, as a
  rebuild reads ahead ([docs/plans/performance.md](plans/performance.md#a-gps-layout-fit-on-the-other-cores)).
- **On every core.** A car's logs are worked on one after the other (each changes the car's timeline), but each
  log's reading (its file read, unpacked and decoded into samples) is done ahead on the other cores while the logs
  before it are worked on, to the very history a log-by-log reading gives
  ([docs/plans/performance.md](plans/performance.md#a-full-rebuild-on-every-core)).
- **A full rebuild builds each day once.** Its timeline is rebuilt once per day of logs (after the day's last log,
  3,000 logs at most), not after each log, beside the Tesla API, TeslaFi and local TeslaMate too, to the very history
  and ids a window per log gives (`crates/sentry-mate/src/window_batch.rs`:
  `a_full_rebuild_by_day_gives_the_history_a_window_per_log_gives`). The days go one after the other: a day's window
  starts at the last settled point the day before's found and keeps the ids of what it rebuilds there. A rebuild of
  a car or a period in place keeps a window per log beside an API input
  ([docs/plans/performance.md](plans/performance.md#a-full-rebuilds-windows-once-per-day)).
- **A full rebuild writes each day's samples and records once.** While it works through a day of logs, its
  samples and the records each log changes (the day's record of its logs, the car's counts, the windows to rebuild,
  the day's firmware notes, the car's newest values and when and from where each came) are held in memory and
  written at the day's end, before and after its window, instead of written (and the records read and written whole)
  for every log: the same samples, records, history and ids (`crates/sentry-mate/src/window_batch.rs`:
  `a_full_rebuild_holding_its_records_gives_the_records_written_for_every_log`). A run killed in the middle of a
  day goes on from that day's first log
  ([docs/plans/performance.md](plans/performance.md#a-full-rebuilds-records-written-once-per-day)). What it wrote
  at a day's end stays in memory to be read through the next day (each log looks for the logs around it in the day
  before), so a log opens no record of the day before
  ([docs/plans/performance.md](plans/performance.md#a-full-rebuilds-day-before-read-from-memory)).

## When a stored file can't be read

A rebuild makes the history again from what is stored, so a stored file that no longer opens (a disk fault, a copy
cut short) is where it can lose something. It never does so quietly:

- **A stored CAN log that can't be read** (its file, or the day pack it is in, is damaged). A **full rebuild** whose
  car has such a log that the history in use was made from **fails and keeps the old history**: that one still has
  what the log held, a new one would not. Its error names the log; put the file back from a backup and start it
  again. A log that could not be read before either (the history in use never had it) is listed with the rebuild's
  errors and left out. A **rebuild of a car or a period** clears first, so it can only say so: it ends `failed`
  with how many logs it could not read (`crates/engine/tests/pipeline.rs`:
  `a_full_rebuild_keeps_the_old_history_when_a_stored_log_cant_be_read`,
  `a_rebuild_that_cant_read_a_stored_log_ends_failed_and_says_so`).
- **What the pages show meanwhile.** A damaged day of samples costs its own readings alone: the lists, charts and
  battery figures go past it and show the rest, and they are whole again once the file reads. The time in each speed
  band fails for a period that needs the day. A page that needs a damaged table answers with an error.
- **A damaged day of decoded samples** (`db/cars/<car>/seg/samples.can` or `charge.can`: a day's file or a
  month's pack). Everything in it is made again from the stored logs, so a rebuild that meets it sets the file aside
  (`<name>.damaged` beside it), widens its window over the time the file covered and decodes the logs of that time
  again, where it used to clear the car's drives and charges and then stop at the file
  (`a_rebuild_mends_a_damaged_day_of_decoded_samples`). A full rebuild never reads those files: it makes them all.
- **A damaged drives table of a car** (`drives.snap` or `drives.log`). The table is read as far as it reads (a
  snapshot's chunks up to the first bad one, and every journal record that opens), the files are put aside (never
  deleted: `db/cars/<id>/aside/<time>/`), and a table of what read is written. A rebuild, a full rebuild and an
  admin's repair (`POST /cars/{car}/repair`) all do this when they meet the damage, then: the rows made from the logs
  are made again (the window of a plain rebuild grows over the time the snapshot lost; a journal's loss has no
  time, so it is all of it), imported rows that did not read are read again from the kept uploads of the imports
  (as the import stored them, each under the id it had; the newest import wins where two hold the same time; a row that is on another car already, or in a lot held for a car, whether an import's move or an odometer check put it there, is left out and said, and so are rows the import's own moves took off this car),
  and the purposes you typed are put back on the drives that are theirs now (a purpose whose drive has no id of its
  own any more goes to the drive that overlaps the second its id names; with none it is kept under
  `purposes-unmatched`, never dropped). What could not be recovered is in the report
  (`GET /cars/{car}/repair`, the notice `data_repaired`): rows from a local TeslaMate's catch-up, imports whose upload
  is gone, rows moved off the car, the changes a damaged journal record held. `crates/engine/tests/pipeline.rs`:
  `a_full_rebuild_mends_a_drives_snapshot_cut_in_half`, `a_full_rebuild_mends_a_drives_snapshot_with_one_bad_chunk`,
  The files are moved aside and the table written again in one step under the car's lock, after the uploads were read, and the report is kept from before the move (running, then done, or failed with where the files are); a repair the server was killed in before its rebuild began has it asked for by the next look at the car, and one whose rebuild failed or was cancelled is ended by the next look at it, with a note. `a_plain_rebuild_mends_a_damaged_drives_table`, `imported_rows_without_a_kept_upload_are_reported_lost_with_their_span`,
  `a_bad_journal_record_loses_only_its_change_and_says_so`, `a_purpose_whose_drive_is_gone_is_kept_aside_and_reported`.
  A damaged table of another kind (charges, states, updates), or a damaged series of an import or an API, also holds
  what no log gives: a rebuild that meets one fails and names the file, and the admins get the notice
  `data_damaged` with what to do: put the car's folder back from a backup with the server stopped (the logs that came
  since are decoded again at the start). The steps are in
  [A car's history file is damaged](install.md#a-cars-history-file-is-damaged).
- **A rebuild that fails is said**: `500 rebuild_failed` with why, an audit entry that says it failed, and the
  notice `rebuild_failed` (`crates/web/tests/system.rs`).
- **A full rebuild carried on after a restart** goes on with the logs left, counts the car's logs from the start
  and rebuilds its windows once per run of logs as before the restart, to the very history an uninterrupted one
  gives (`crates/sentry-mate/src/window_batch.rs`:
  `a_full_rebuild_carried_on_after_a_restart_gives_the_same_timeline_per_run_of_logs`).
- **A rebuild of a period** rebuilds its windows once per run of logs too, to the very history a window per log
  gives, ids included (`a_rebuild_of_a_period_gives_the_same_timeline_per_run_of_logs`). Where its end cuts a
  drive or a charge, the part after the end is kept, and a window that reaches it before the drive's head is
  decoded makes a drive or charge of it with the id of its first sample; the whole one keeps its start's id only if
  a row with that id is stored, else the id of the first old row it overlaps. So the id depends on the windows
  rebuilt before the head: the rebuild notes where the earliest cut drive or charge began (before it clears, on
  its mark), gives the logs from an hour before that a window each, and the logs before, which carry none of its
  samples, one per run (`a_rebuild_of_a_period_cutting_a_drive_or_charge_gives_the_same_timeline_per_run_of_logs`:
  ends at every point of a drive and of a charge, gaps, two cars, a restart, a start that moves earlier). It
  stays a window per log where it cannot be told that the logs before are free of the drive: logs stored and not
  worked on yet outside the period, a window grown over a damaged file (above), a mark kept by an older
  version, a restart that finds rows already rebuilt at or after the logs left, and a car with an API input. The
  hour is an assumption of the engine (a log is about a minute long): a drive whose start the rebuild moves
  earlier than the stored one by more than that came out the same in the tests (2 hours 18 minutes earlier), but
  nothing proves it in general.

## Version changes

A version is bumped only when what is stored would really come out otherwise, and each bump names the test that
shows the output changing (`engine::versions::BUMPS`; the test `versions_bumped_have_a_proof` fails otherwise).

<a id="decode-2"></a>
### decode-2: a failed log's hole is a few minutes

A log that failed its check leaves a hole (unknown, never asleep) of a few minutes only around its name's start,
whatever its unsigned sidecar claims. Before, a sidecar could make a long stretch unknown.
Proof: `failed_logs_are_unknown_for_their_own_minutes_whatever_their_sidecar_claims`.

<a id="decode-3"></a>
### decode-3: firmware fingerprints

Each log's firmware fingerprints are kept, and software updates are found from them. Older logs are read again for
them. Proof: `a_flapping_install_is_one_update_and_stored_ones_regroup_with_their_name`.

<a id="decode-4"></a>
### decode-4: a left-out log's hole is its own minute

A log that was left out (it failed its check, or its frames name another car) leaves a hole of its own span alone:
its sidecar's span held to its name's minute and the few seconds before it. Before, the hole could run up to three
minutes past its start when the log was worked on after newer data of the car (a logger's backlog behind its new
logs), so the same logs stored a longer hole than a full rebuild, which works on them oldest first, stores. Holes
stored before are made again. Proof: `a_backlog_worked_on_behind_new_logs_stores_what_a_full_rebuild_does`.

<a id="rules-2"></a>
### rules-2: positions are worked out differently

A fix is one input's latitude and longitude, and fixes that cannot be real (a placeholder, or a jump faster than a
car drives from the fixes around it) are left out, so no drive starts or ends where the car never was.
Proof: `bad_fixes_at_the_start_or_end_and_placeholders_are_left_out`.

<a id="rules-3"></a>
### rules-3: charging efficiency over one span

A charge's energy added and grid energy are measured over one span, or the charge says they are not (its
efficiency is then not shown). Proof: `a_charge_whose_energies_cover_different_spans_shows_no_efficiency_and_says_why`.

<a id="rules-4"></a>
### rules-4: energy and distance are summed differently

A charge's grid energy counts every phase in use. A reading counts in an energy sum until the next second that has
it (an API's for 150 s at most), so readings far apart leave no energy out. A drive whose odometer was first read
late or last read early has the GPS distance of the rest. Proof: `grid_energy_counts_every_phase`.

<a id="rules-5"></a>
### rules-5: drives and charges are worked out differently

A drive an API read (readings seconds to minutes apart) runs up to the first reading that sees the car parked, and
ends at that reading's odometer and position: the stretch after its last reading in D is no longer left out. A last
odometer reading further from the first than the car can have driven in the time between them (one bad value) is
passed over for the one before it. With no odometer, a GPS step that ends where the car stands is left out only when
it is short (5 s at most) or starts standing too, so fixes far apart lose no distance before a stop. Charging shorter
than a minute that added less than 0.05 kWh (a scheduled charge that starts and stops at plug-in, a failed
handshake) is no charge. Proof: `api_only_drive_keeps_its_last_leg`.

<a id="rules-6"></a>
### rules-6: a charging car is not asleep, and a short quiet is no sleep

While a car AC charges its vehicle and chassis buses can go quiet for a long time with the charger running. Quiet
buses alone no longer make the car asleep: a stretch of a quiet gap where a second says it charges (the car, an API
input, or power into the pack) is online with no bus awake, and a charge goes on across it as one charge. That second's
word holds until one says it stopped or the cable is out, and with none for the time to full it gave (the car's figure,
else the energy still to add at the power then) and 15 minutes, two hours at most; when the first data after the gap
still says charging, for the whole gap if that time to full and slack reaches its end (a charge the next night is a new
charge). A `# not recorded` pause or a hole in such a stretch stays unknown, and no charge counts its time as charging;
the stretch ends where the pause or hole starts and is not taken up again after it (only a new second that says the car
charges, from the pause or hole on, counts), so a rebuild of a window that starts at it gives the same.
The rest of a quiet gap is asleep only when it lasts five minutes (a bus pausing for a minute is no sleep); one that
ends sooner is online. A sleep that goes on past five minutes is detected as before, from the last frame, or from where
the last word of charging ran out; a gap with nothing after it yet is asleep from there too. Proof:
`an_ac_charge_with_both_buses_quiet_for_ten_minutes_is_one_charge_and_never_asleep`.

A drive's and a charge's start and end % (in the lists, on the timeline and in MQTT's drive and charge events), a
charge curve's % and a track point's % are the car's own figure (the screen's, else an API input's `battery_level`),
never Sentry Mate's estimate from the pack's energy or the rated range: seconds with only the estimate are passed over
for the nearest one with the car's figure, or the row has none (a parked spell's ends the same); the stored seconds
keep the estimate for the figures worked out with it.
Proof: `a_drive_shows_the_cars_own_figure_at_its_ends_never_the_estimate_of_its_first_and_last_seconds`,
`a_charge_shows_the_cars_own_figure_at_its_ends_and_on_its_curve_never_the_estimate`.

<a id="rules-7"></a>
### rules-7: the ideal range and a reading of 0 are read differently

A CAN log's ideal range is kept only beside a rated range it can go with: 0.8 to 1.5 times it (within 15 km of it
while both are short). On some builds the frame's ideal range is not one at all (about two and a half times the
rated range on a Model Y), which made the ideal range shown, and the ideal energy factor worked out from it (about
100 Wh/mi), impossible. The Tesla API's, TeslaMate's and TeslaFi's ideal ranges are not touched. Whatever the
samples, `/efficiency` never shows an energy factor outside 150 to 450 Wh/mi (one worked out or imported; a typed
one is the owner's) and leaves out a day whose rated over ideal range is outside 0.65 to 1.25.
A battery %, range or pack energy of exactly 0 beside another figure that says the pack is far from empty (the
messages a car sends at a wake-up, before the screen or the pack has worked its figure out) is no reading: before,
one such 0 was kept and the Overview's battery chart carried it through the night as a flat 0 %. `/series` leaves
such a 0 out of samples stored before, and of the imports' and APIs', as it reads them.
What a file import brought (TeslaMate, TeslaFi, a plain export) is judged as it is read, never when it is stored: a
value no car can have, or one that jumps away and comes back within ten minutes, is left out alone, and an imported
drive or charge that has one is put right by its own samples (`crates/timeline/src/guard/imported.rs`). An import made
long ago is covered too, with nothing to import again; no rules version changes. Only what is kept of the days that
have an import is worked out once more, as it is asked for.
Proof: `what_an_import_stored_is_judged_as_it_is_read`, `a_right_file_is_not_touched`.
And of the two before: `an_ideal_range_that_cannot_go_with_the_rated_range_is_left_out`, `a_zero_beside_a_figure_that_says_otherwise_is_no_reading`.

<a id="rules-8"></a>
### rules-8: the local TeslaMate's battery % is read differently

TeslaMate publishes a value on MQTT only when it changes, and the broker keeps each topic's last value and sends it
again at every subscription. Before, the server put the battery % (`battery_level`, `usable_battery_level`) it had
last heard into every sample it made for another value, with that sample's time, and took the broker's kept copy at a
connection as a reading of that moment: a figure hours old (80 %) came back with a new time, and once the car's
screen had been quiet for ten minutes it stood over the car's newer figure (99 %). Now a sample holds the battery %
only when TeslaMate sent a new one since the sample before, and a kept copy at a subscription is a reading only when it
is another % than the server had (or, after a start, than the one stored last): the car charged while it was away. The
samples stored before are read the same way: in the local TeslaMate's stream, a % the same as the one before it (the
newest stored before a read is looked for up to two days back) is no new reading (the drives', charges' and battery chart's figures come from the car's other inputs there). The other
inputs, and the local TeslaMate's other values, are not touched.
Proof: `the_local_teslamates_battery_level_sent_again_is_no_new_reading` (and, for what is stored from now on,
`an_old_battery_level_is_never_given_a_new_time`, `the_brokers_kept_battery_level_at_a_subscription_is_not_a_new_reading`
in `crates/tmlocal/src/map.rs`).

<a id="rules-9"></a>
### rules-9: a drive's end odometer below its own start is not stored

A drive the Tesla API sees ends at the API's parked reading and its odometer. When that reading (or any last
reading) was more than a km below the drive's own start, the drive still stored it as its end odometer: a value that
cannot be right, which the car's odometer series (Statistics, Mileage, Compare) then had to pass over, and before the
series looked past single readings it left out every reading after it (a week of drives read as 0 km by odometer).
Now the drive's readings in between tell which of the two is wrong, and that one is not stored: readings above the
end make the end wrong, readings below the start (a start read high from a stale sample or another input) make the
start wrong. The wrong one gives way to the drive's reading in between nearest to it that the other end reaches,
taking the readings one by one from that end, each never going back by more than a km and no further on than the
GPS says the car went since the one before it, plus a km (only where the GPS measured nothing between them, as far
as the car could have driven in that time): a wrong end to the last reading the start reaches, a wrong start to the
first reading the end reaches back. That reading is then taken only if it reads within a km of the trusted end's
own reading, past 1.25 times the GPS distance (an odometer reads a few % more than the GPS; the same allowance the
car's odometer series gives a reading over the km the drives logged) from the last fix at or before the earlier of
the two to the first fix at or after the later one. With no fix at or before the earlier one (a GPS cold start),
the distance runs from the first fix after it; with none at or after the later one, up to the last fix before it;
with fewer than two fixes from the one to the other, the reading is never taken. So readings minutes apart (an
API's) never carry each other further from the trusted end than a km past 1.25 times what the GPS shows the car
went (each step of the chain may also be 1.25 times its GPS distance plus a km), and a stray reading in between (a
stale high value before the end, a 0 after the start) further off than that, however far apart the
readings, is never stored as an end, while on a long drive the true end is still taken. The drive keeps its
distance (from GPS where the odometer says nothing). With nothing in between to tell, no reading in between that
the trusted end reaches, or the one reached too far from it, both are stored as read and the series weighs them
against the car's other readings. An end below the start by up to a km (an odometer read in steps) is kept as
before. Proof:
`an_end_odometer_below_the_drives_own_start_gives_way_to_its_last_true_reading`, `a_start_odometer_above_the_drives_own_readings_gives_way_to_its_first_true_reading`, `a_stray_reading_in_between_is_never_taken_for_a_drives_wrong_end`.

<a id="rules-10"></a>
### rules-10: a Model 3 or Y's ideal range is not read from CAN

The Model 3/Y DBC names a signal of 0x33A `UI_idealRange`, beside the rated range (`UI_Range`). On the cars checked
it is no range at all but a counter that counts up and wraps round, whatever the pack does; at times it sits close
enough to the rated range to pass the rules-7 check (0.8 to 1.5 times it), and the Overview then showed it as the
ideal range (about 393 km beside a smaller rated range). It is no longer read: a Model 3/Y's samples, drives and
charges keep no ideal range from its CAN logs, and its Now, the Overview, MQTT's `range_ideal` and the Stream Deck's
ideal range show none (an API input's ideal range, the Tesla API's, TeslaMate's or TeslaFi's, still shows). Where a
viewer chose ideal range, the web pages (the Overview's gauge and battery chart, a drive, a trip) and the Stream Deck
show the rated range for such a car instead, named as the range the car shows. With no ideal range the Efficiency page
has no ideal energy factor for such a car and shows the rated one alone. A Now kept from before drops the ideal range
of SMO's it held at the car's next rated range, whichever input's rated range the Now shows. The legacy Model S/X
set's ideal range (0x338) is read as before. Proof: `the_model_3_y_ideal_range_counter_is_not_read`.

<a id="rules-11"></a>
### rules-11: a Model 3 or Y's motor power read where the car sends it, and no heading the car never gave

The Model 3/Y DBC puts the drive units' power (0x266 `RearPower266`, 0x2E5 `FrontPower2E5`, 11 bits signed, 0.5 kW)
at bit 0. On a current Model Y it starts at bit 41: read from there, the rear and front power add up to the pack's
power (its voltage times its current, 0x132) within a median 0.7 kW over a day of driving, accelerating and
regenerating alike, and read about 0 standing still; read from bit 0 they went nowhere near the pack's power and gave
hundreds of kW standing in D or P (about -382 kW and -510 kW). `override.dbc` reads both at bit 41. Only one
firmware was checked (one Model Y's logs), and no reading above about 128 kW per drive unit was seen there, so the
layout of the field's top bits is known only as far as those readings go.

The drive units' power is now checked against the pack's power. Standing still (a drive unit speed of 1 km/h or
less, or a GPS speed of 5 km/h or less where no drive unit speed is sent) it is a reading when the two together are
within 15 kW of 0 (the pack may give more to the heating) or of the pack's power (the second of a launch), and with
the pack's power not known only near 0. Moving, or the speed not known, it is a reading unless the two together are
further from the pack's power than 25 kW or 30% of it, whichever is more: a firmware that still sends the power at
bit 0 has other fields (excess heat, power limit) at bits 41-51, which no pack's power follows. On the checked car the
real reading is off the pack's power by a median 0.7 kW (90% within 3.2 kW). With the pack's power not known while
moving it is a reading as before. With no gear known it is one only past those speeds (a GPS reading 1 km/h standing
still is no moving). The motor power a drive's samples keep is the motors'.

Some cars send 0x3D9's `UI_gpsVehicleHeading` only as raw 0 and 1 (0° and 0.0078°: the low bits of a field that
holds no heading on that bus), driving or not. The raw 1 counted as "another heading", so it vouched for the 0s and a
drive showed due north throughout. A raw 0 or 1 now counts as a heading only from a car that has sent another heading
within ten minutes; samples keep no heading from such a car, and a Now kept from before drops a raw 0 or 1 of SMO's at
the car's next sample without a heading. Any other heading counts as before, a few tenths of a degree either side of
north too, so a car setting off northbound at the start of a log keeps its heading. Proof:
`the_drive_units_power_from_the_raw_bytes_of_0x266_and_0x2e5`, `the_drive_units_power_standing_in_d_and_with_only_a_gps_speed`,
`the_drive_units_power_while_moving_goes_with_the_packs`, `a_heading_of_raw_0_and_1_alone_is_no_heading`.

<a id="rules-12"></a>
### rules-12: a Model 3 or Y's tyre pressures on the wheels the car gives them for

0x219's page 5 has the four tyre pressures in one order always: front left, front right, rear left, rear right (checked
over a month of one Model Y's logs against an input that names the wheels). They were taken for the pressures of four
sensors, put on the wheels those sensors are on, and the sensors' wheels were read where an older layout has them, at
bits 32-34 of pages 0-3. A current car has the sensor's own battery voltage there, so the four rarely named each wheel
once, and where they did (a log in about a thousand) that log's pressures, and ten minutes after it, went to other
wheels. The pressures now stay as page 5 has them, and Sentry Mate always knows which wheel each is.

Pages 0-3 are one tyre sensor each, read where the car sends them: the temperature in byte 3 (byte 2, read before, is
the pressure again), the sensor's battery in byte 4 (0.01 V from 1.5 V) and the sensor's wheel in bits 40-42. The wheel
puts the temperature and the battery on their tyre; while the car knows none of the four (after a tyre change) it shows
the sensors in their own order, and so does Sentry Mate. Only the pressures are in the stored samples; the car's Now
gets the temperatures and the batteries, the last readings of the stored logs after the rebuild. Proof:
`the_tyres_from_the_raw_bytes_of_0x219`, `the_sensors_readings_go_to_the_wheels_they_say_or_to_none`,
`the_tyre_sensors_decode_from_0x219_pages_0_to_3`, `an_older_log_still_gives_the_tyre_sensor_batteries`,
`the_switch_keeps_a_newer_now_and_puts_the_rebuilt_tyre_batteries_in_it`.

<a id="rules-13"></a>
### rules-13: no speed for a parked Model 3 or Y from another message's figures

The drive unit sends the car's speed while it is awake. While it sleeps, in a parked car, the speed was read from the
GPS speed in 0x3D9. Newer software sends two other signed figures in that message (all of them in one Model Y's logs,
parked and driving), so parked seconds got speeds of 0 to 255 km/h the car never had. The message is now read as the GPS speed only when it is laid out as one (the speed limit's offset beside it), and gives a
car in P no speed. Both turn signals for under two seconds, the flash as the car locks, are no longer the hazard lights.
Drives and charges go by the gear and the charger and stay. Proof: `the_other_layout_of_0x3d9_is_no_gps_speed`.

<a id="rules-14"></a>
### rules-14: one-phase charges, charges an API reads slowly, and TeslaMate's repeats

A Model 3 or Y's charger runs several of its own legs side by side on a line of one phase, and they were counted as
phases of the line. The phases are now the line's, as the car says it, else worked out from the line's power. A charge
an API read runs up to the reading that sees it over (it ended a second after the last reading that saw it charging),
and has all its energy however slowly the API is set to be read. An odometer or range the local TeslaMate only repeated
beside another value, while the car is not in use, no longer stands over what another input read since. Readings that
can not be right (a record whose values came in the wrong places, the empty first seconds of a waking car) are left out
of the history as it is read ([how they are told](cars-and-bridge.md#readings-that-can-not-be-right)); the stored ones
stay. Drives and charges are made again from the stored data; nothing is imported again. Proof:
`a_charge_read_every_ten_minutes_has_all_its_energy`.

<a id="trust-2"></a>
### trust-2: a chain break fails only the log that breaks it

A break in a car key's chain of logs fails only the log that breaks it, not those after it. The logs that failed
under the older rules are checked again once. Proof: `a_chain_with_one_bad_log_fails_that_log_alone`.

<a id="trust-3"></a>
### trust-3: an unsigned log says why it is unsigned

The record of a log without a signature says which kind it is: no sidecar came, its sidecar has no `integrity`
object (made before the CAN Bridge signed logs), its sidecar says `signed: false`, or the bridge could not sign it.
Data health shows the kind and an admin can choose to use such logs of a paired car ([security](security.md)). The
logs that failed under the older rules are checked again once, which gives their records the kind; nothing else
about them changes. Proof: `unsigned_logs_judged_by_older_rules_learn_why_they_are_unsigned`.

## Adding a version change

1. Write the test that shows the stored output changing (it fails on the old rules, passes on the new).
2. Bump the version (`crates/engine/src/records.rs` `DECODE_VERSION`, `crates/timeline/src/timeline.rs`
   `RULES_VERSION`, or `crates/trust/src/lib.rs` `RULES_VERSION`).
3. Add a `Bump` to `crates/engine/src/versions.rs` naming that test, and a heading here with the anchor
   `<part>-<version>`.

`cargo test -p engine versions` fails until all three are there.

A change of the DBC files needs none of this: their digest is part of a history's version, so any change of them
starts a full rebuild by itself. The one exception is a signal added only to be shown (on Signals, or as a value of
the car's Now) that nothing stored is worked out from: named in `dbc::NOT_IN_HISTORY` (`crates/dbc/src/lib.rs`), it is
left out of the digest and nothing is made again. `/signals` decodes the stored logs as it is asked, so such a signal
shows for old logs too. Proof: `a_signal_no_history_is_made_of_leaves_the_version_as_it_was`.
