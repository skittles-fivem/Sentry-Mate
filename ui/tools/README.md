# UI tools

| Tool | What it does |
|---|---|
| `sync_shared.py` | Copies the shared browser modules (`ui/shared/*.js`) into every pack's `web/shared/` (the built-in packs of `ui/packs`: Instrument; not the archived ones of `ui/archived`). |
| `first-css.js`, `first-css.test.js` | Writes the copied part of the Instrument pack's `first.css` (what the first paint needs, linked in `<head>`) from the marked parts of `app.css`: `node ui/tools/first-css.js` after a change in one of them, `--check` changes nothing. `node --test ui/tools/first-css.test.js` runs the check and looks that no font face stands in both sheets, that `index.html` links `app.css` last, and that the bars it draws use the sprite's shapes and hold nothing to tap. Needs no browser. |
| `first-paint.test.js` | `node --test ui/tools/first-paint.test.js`: the first paint in Chromium, WebKit and Firefox on the dev server with `app.css` and the scripts held back: a phone's bars, upright and on its side, light and dark, at several interface sizes, are painted without them and stay where and as they are when `app.css` comes in and when the real frame is built, which holds the same parts; a computer, a browser not known to be signed in and the sign-in page show none of it; and each page's style sheet stands behind `app.css`, whether `boot.js` or the router asked for it. Skipped without Playwright, and each browser where it is not installed. |
| `builtin-packs.js` | The built-in packs (every folder of `ui/packs` with `ui.json` and `web/index.html`, as the server embeds them: Instrument alone). The browser tests that run on every pack loop over this list, so an archived pack drops out of them. |
| `check.js` | The page checker: opens a pack's pages in Chromium on the dev API server (or a real server) and reports what is wrong. |
| `perf/` | Delivery measurement on the real server (release build, seeded made-up cars): each pack's car, drives, drive, charges, battery, statistics, settings and settings-integrations pages (`--pages all`: every page of `perf/pages.js`), cold and warm, on an emulated phone with 4x CPU slowdown and a Fast 3G-like network (or an unthrottled desktop, `--desktop`), and in-app navigation between them (`--nav`); bytes, requests, protocol, first paint, time to usable, long tasks, duplicate API calls. `perf/README.txt` says how to seed and run; `perf/compare.js` puts runs side by side. Results: [docs/plans/performance.md](../../docs/plans/performance.md). |
| `bundle/` | The release build's bundler: `npm ci --prefix ui/tools/bundle && node ui/tools/bundle/bundle.mjs OUT` writes each built-in pack's scripts bundled and minified (esbuild, pinned by `bundle/package-lock.json`; each page its own entry at `pages/<id>.js`, the code pages share in `core/c-<hash>.js` chunks) and its style sheets and `boot.js` minified. `crates/web/build.rs` embeds them with `SENTRY_MATE_UI_BUNDLE=OUT` and the server serves them in place of the sources' files of the same path; a pack's download and an uploaded pack laid over a built-in one keep the sources. `.github/build-binary.sh` (the Image workflow) runs it; tests, a plain `cargo build` and the dev server serve the sources as they are. |
| `pixel.js`, `stable.js`, `hover.js` | The in-page parts of `check.js --pixel`, `check.js --stable` and `check.js --hover`. |
| `ready.test.js`, `ready_math.test.js` | `node --test ui/tools/ready.test.js`: "Ready to drive" on the Schedules page in Chromium on the dev server: a time added and deleted, the Heat battery button, a limit above the everyday one, what is off and why, and a phone; `ready_math` its words without a browser |
| `menu-tabs.test.js` | `node --test ui/tools/menu-tabs.test.js`: Car control, Maps and addresses and Import are tabs of Controls, Display and units and Data health, the finder finds them, and the footer leads to Help. |
| `map-tiles.test.js` | `node --test ui/tools/map-tiles.test.js`: in every built-in pack, a page loaded with tiles offline shows OpenStreetMap tiles once an admin turns them on and the person moves to a map inside the app (the page loads itself again once, for the server's new policy), the same after a switch to OpenTopoMap, and every tile request carries only the page origin as Referer; and Settings: Maps and addresses and Settings: Cars at 360 px with a long zone name (America/Argentina/Buenos_Aires) keep the tile terms and the zone button for new cars inside the window. The tile servers are answered inside the browser; nothing leaves the machine. Skipped without Playwright. |
| `place-names.test.js` | `node --test ui/tools/place-names.test.js`: long place names and addresses in Drives, Logbook, Trip and Charges, and the GPS layout line of Data health, in Chromium on the dev server at 375 and 1440 px: up to two lines, the whole name reachable, no page wider than its window, the logbook's rows of one height. Skipped without Playwright. |
| `long-values.test.js` | `node --test ui/tools/long-values.test.js`: every page in Chromium on the dev server with long values in every answer (car, place, address, software and tariff names, costs in rupiah, a high odometer, grid energy known for a part of the charges), on a phone, at 1024, 1440 and 2560 px and at an Interface size of 110 and 125 %: no page is wider than its window, and no value of a list ends past it. Skipped without Playwright. |
| `account-zone.test.js` | `node --test ui/tools/account-zone.test.js`: the account's own time zone (Settings: Display and units, `/me/preferences` `time_zone`) in Chromium on the dev server with the browser in UTC: picked in the Time zone list and saved; in Pacific/Auckland and America/Los_Angeles the clock at the top, the Connections overview's Today (the hourly counters from the viewer's midnight, "since 0:00 NZDT" / "PST", never the server's UTC day) and a build made at 01:14 UTC on Dec 1 (Dec 1 in Auckland, Nov 30 in Los Angeles, the time on hover) follow it; Automatic brings the cars' own zone back. Statistics' mileage charts name the months and days the table does (also with cars of two zones on Automatic), the period picker says whose time zone it is, a pack replacement typed as a date is shown as typed, and a charge's cost note names the zone its price is applied in. Places opened first shows its times in the zone the clock shows, not the browser's, and the same after Back. Skipped without Playwright. |
| `usual-minute.test.js` | `node --test ui/tools/usual-minute.test.js`: the usual time of day charging starts at a place (`usual-minute.js`), also around midnight; and the words for whose time zone a page shows (`zoneOwner` of `ui/shared/time.js`). Needs no browser. |
| `overview-last-known.test.js` | `node --test ui/tools/overview-last-known.test.js`: the Overview of a car that an import alone knows in Chromium on the dev server: its last known battery %, place and time as last known, never as live, until the car's own values come. Skipped without Playwright. |
| `overview-charging.test.js` | `node --test ui/tools/overview-charging.test.js`: the Overview's charging in Chromium on the dev server: a slow charge that began 40 hours ago shows its part of the last 24 hours, with only that part's energy; "usually starts at" is written in the account's language. Skipped without Playwright. |
| `build-dates.test.js` | `node --test ui/tools/build-dates.test.js`: build dates in the page's time zone (the account's own when it chose one, else the cars'), in Chromium on the dev server (`--release-check newer`, `/about` and `/release` routed to a made-up build at 01:14 UTC on Dec 1): Settings: Server and access's Built and Newest published rows, the footer and Help say Nov 30 (Pacific time, the dev cars' zone), never UTC's Dec 1, with the full time (5:14 PM PST) in each hover title. Skipped without Playwright. |
| `server-update.test.js` | `node --test ui/tools/server-update.test.js`: a tab open across a server update in every built-in pack, in Chromium on the dev server: after `POST /__dev/new-build` and the tab coming back into view, a link to Data health loads that address in full and the page loads; a page module that fails once is loaded again with a full load; one that keeps failing says "Sentry Mate was updated or a file could not load" (`page_failed`, never "No answer from the server") with a Reload button, and the tab title and the trail name Data health, not the page before. `PACKS=a,b` runs only those. Skipped without Playwright. |
| `import-upload.test.js` | `node --test ui/tools/import-upload.test.js`: the Import page's upload in Chromium on the dev server, its requests held or broken by the test: Pause and then "Go on" send the rest, a broken connection shows the file chooser at once and the same file finishes it, a TeslaFi import of several files lists each with its rows, and one wrong file among several is told from an upload with no TeslaFi data, and the note under Progress says in each state whether the page may be left. Skipped without Playwright. |
| `import-match.test.js` | `node --test ui/tools/import-match.test.js`: the Import page's matching of cars in Chromium on the dev server, its requests held by the test: two matches chosen quickly go one after the other, both stay as chosen and Start waits for both; a refused match goes back to what it was and the one behind it is still sent; no match can be chosen while a start is under way, and a failed start can be tried again. Skipped without Playwright. |
| `settings-maps.test.js` | `node --test ui/tools/settings-maps.test.js`: Settings: Maps and addresses in Chromium on the dev server with its saves held: two changes right after each other are both saved, and a refused address stays with its reason when a choice is saved. Skipped without Playwright. |
| `settings-typed-text.test.js` | `node --test ui/tools/settings-typed-text.test.js`: saves on a car's settings page, the MQTT page and Display in Chromium on the dev server: a typed price, a free Supercharging range that was refused and a typed MQTT login stay when another setting is saved, a refused software version says why also when the page was drawn again before the answer, two changes right after each other are both saved (the first save held), and the list of connections names no Remove on its rows. Skipped without Playwright. |
| `setup-restore.test.js` | `node --test ui/tools/setup-restore.test.js`: first set-up in Chromium on a fresh dev server: giving up a restore while its file uploads keeps the three choices on the page. Skipped without Playwright. |
| `setup-give-up.test.js` | `node --test ui/tools/setup-give-up.test.js`: first set-up in Chromium on a fresh dev server: giving up a move whose old server was asked to finish and doesn't answer: the button is busy while the server asks, the copy stays until "Remove the copy anyway" is chosen by itself, and the words shown are the server's. Skipped without Playwright. |
| `remove-car.test.js` | `node --test ui/tools/remove-car.test.js`: "Remove this car" on a car's settings page in Chromium on the dev server, at 1440 and 390 px: what the dialog says, nothing removed without the name, the tick and the password (and the code), one request for two presses, the page while the car goes and while the server is away (`--car-removal restart`), a removal that stops and is tried again (`fail`), files left over (`stuck`), a request that got no answer, an admin of some cars, and another tab that leaves the page of the car that is gone. Skipped without Playwright. |
| `sidebar-car.test.js` | `node --test ui/tools/sidebar-car.test.js`: the side bar's car in Chromium on the dev server: a late answer about the car shown before does not put that car back. Skipped without Playwright. |
| `battery-no-health-test-card.test.js` | `node --test ui/tools/battery-no-health-test-card.test.js`: the Battery page has no battery health test card (with a test going on, and with two that ran through), the car overview's banner links nowhere, and the Timeline's health test row is plain history with no link to a card. Skipped when Playwright is not installed. |
| `battery-figures.test.js` | `node --test ui/tools/battery-figures.test.js`: the Battery page of every built-in pack in Chromium on the dev server, given a `/battery` answer the made-up cars do not have: a capacity that reads above the value when new (no loss, the note `reading_above_new`) and logged charges of no known kind (`lifetime.unknown_kwh`). Every pack says why no loss is shown and shows those charges as their own part of the energy into the pack, not as AC. The list of parked spells starts with 20 rows, read once, and loads the rest as its box is scrolled to its end. Skipped without Playwright. |
| `battery_pack.test.js` | `node --test ui/tools/battery_pack.test.js`: the figures behind the Battery page's Pack card (`battery-pack-math.js`): the layout picked by the brick count (96: modules of 23, 25, 25 and 23 with the centre two 1854 mm long against 1715; 106: 25, 28, 28, 25; 108: 26, 28, 28, 26 probable; 110: five modules of 22 lying across the car; 92: four of 23 estimated; any other count a plain grid), the numbering for each of the two choices (brick 1 at the front or rear, modules left to right or right to left) with every brick once, the card's note (Tesla does not publish brick 1, which layout, how sure, the numbers are the car's own), the choice kept per car in this browser (`pack-orient.js`) and a broken store giving the default, the average, spread and extremes of the voltages (bricks with no reading left out, a tie to the lowest number), the colour scale (10 mV floor, 5 mV steps, under 1 mV neutral) and when the map is current (not stale, not asleep, sent within 5 minutes), and `brickTones`, which the card draws each brick from (the old tile rules). Needs no browser. |
| `overview_temps.test.js` | `node --test ui/tools/overview_temps.test.js`: the figures of the Overview's Temperatures card that only the car's CAN bus gives (`car-temps-math.js`): each drive unit with its stator, magnet and inverter (front first, a unit with no stator reading left out, the power only through the page's rule for figures shown while driving), the charge port's pins in pin order with the hottest (none sent: no row; a pin of raw 0, -55 °C, comes from the server as none), the climate set points' LO (15) and HI (28), the rule for a figure shown only while driving (measured against the newest value of the logs or the live stream), and the % a charge's figures go to. Needs no browser. |
| `car_paint.test.js` | `node --test ui/tools/car_paint.test.js`: the body colour of the drawn car on Settings: Cars (`car-paint.js`): an admin's colour first, else the paint the car reports by name (the Tesla API's `PearlWhite`, the car's own `Pearl White`, finish words like `Multi-Coat` and `Metallic` dropped, a colour word when no name matches), else silver, and the ink that reads on each colour. Needs no browser. |
| `car_picture_math.test.js` | `node --test ui/tools/car_picture_math.test.js`: the figures behind a car's top-down picture (`car-picture-math.js`): the 13:28 crop box that holds any picture and is accepted by the server's rules, the rules at their edges in the server's words (shape to 2 %, ranges, overlap), the picture's sizes, the nested drawing's viewBox, zoom that keeps the point under the pointer, moves kept over the picture, and the drawing's own parts (wheels, axles, motors, pack floor, port) inside its 260 by 560 frame with the pack between the axles. Needs no browser. |
| `vehicle_picture.test.js` | `node --test ui/tools/vehicle_picture.test.js`: a car's picture in Chromium on the dev server (`--car-pictures`): the Overview draws no car and asks for no picture (the fleet page and a car that has one), Settings: Cars (choose, fit by keyboard and buttons, PUT with its crop, PATCH, remove, body colour; a watch account without controls; the fit dialog on a phone; R pressed twice). |
| `battery-pack.test.js` | `node --test ui/tools/battery-pack.test.js`: the Pack card of the Battery page in Chromium on the dev server: c1's 96 bricks in four modules of 23, 25, 25 and 23 numbered tiles with the lowest and highest outlined and a readout of the brick under the pointer (1440 and 390 px, light and dark, no horizontal scroll, tiles at least 24 px tall on the phone) and the ring texture as a background; c2's 106 bricks in modules of 25, 28, 28 and 25; `--pack-bricks 110`, `108` and `92` (five modules across the car; the two guesses marked) and `64` (the plain grid saying no layout is published); the two numbering choices (Brick 1 at, Modules numbered) renumbering the map, kept for the car in the browser only, surviving a reload and not touching another car; `--now-scene asleep` dimmed as Last known; `never-seen` with no tiles; a brick with no reading an empty tile, never 0 V; and with the clock running a brick's voltage changing on the open page with no reload. Skipped without Playwright. |
| `statistics-logged-distance.test.js` | `node --test ui/tools/statistics-logged-distance.test.js`: Statistics of every built-in pack in Chromium on the dev server, given a `/statistics` answer whose periods with drives had every odometer reading left out (`distance_odometer_km` null): each such row shows the logged distance with the note "logged; no odometer" (and why on hover), and the Distance total is the logged distance and says no odometer reading was usable, never a blank or 0 by odometer; and with one row, the Totals' net and gross consumption are that row's own. Skipped without Playwright. |
| `scroll.js`, `scroll.test.js` | The scroll check: scrolls each pack's key pages (Data health, car, drives, charges, statistics, Settings: Server, logbook) with the mouse wheel on a 4K screen while a rebuild runs on the dev server (`--rebuild-running`), and fails a page with a frame over 50 ms (measured again once, and failed only when it repeats); frame times, long tasks and a DevTools trace of each scroll. `node --test ui/tools/scroll.test.js` runs it at 1920x1080 at scale 2 (`SCROLL_PACKS`, `SCROLL_SIZES` to change). Skipped without Playwright. [Below](#the-scroll-check-scrolljs). |
| `car-map-scroll.test.js` | `node --test ui/tools/car-map-scroll.test.js`: each built-in pack's car page in Chromium on the dev server with a car that is driving (`--sse-interval-ms 500`): the car's marker follows the car while the page rests, is not moved (the map is not drawn again) while the page is being scrolled or the map is out of view, and catches up once the scroll has rested with the map in view. Skipped without Playwright. |
| `phone-cards-snap.test.js` | `node --test ui/tools/phone-cards-snap.test.js`: Drives, Charges and Battery in Chromium's phone emulation on the dev server: every card of a table is a whole number of px high and the whole-pixel snap moves none of its cells (on a computer the rows are lines of cells). The heat maps of Charges: nothing is written on their cells on a phone, whole columns on a computer. Skipped without Playwright. |
| `logbook-scroll-snap.test.js` | `node --test ui/tools/logbook-scroll-snap.test.js`: each built-in pack's logbook in Chromium on the dev server while a rebuild runs (`--rebuild-running --rows-every-s 1`): while its long list is scrolled without a rest the page is not set on whole pixels again frame after frame (the list's table changes height as its window moves; that waits for the scroll to rest), and the panels above the list are made again only when their figures changed. Skipped without Playwright. |
| `print-virtual-list.test.js` | `node --test ui/tools/print-virtual-list.test.js`: the logbook's long list of every built-in pack in Chromium on the dev server (`--drives 600`): on the screen only a window of rows is in the page, also after a scroll; on `beforeprint` and in print media every row is drawn (the print style sheet still gives the box its full height, no sideways overflow, no menu rail), and after `afterprint` or the screen media the list is windowed again at the place it was scrolled to. Skipped without Playwright. |
| `jumps.js`, `jumps.test.js` | The jump check: every page of every pack loaded and scrolled through on an iPhone 15 and an iPhone 13 mini in WebKit, a 390x844 phone in Chromium's mobile emulation and a 1440x900 desktop, with scroll anchoring off in WebKit as in Safari on iOS; fails a page that moves what is on screen (jump score or layout shift over 0.02), resizes a block above the screen while it is scrolled, or scrolls by itself and moves what is on screen. `node --test ui/tools/jumps.test.js` runs all of it, `check.js --pack NAME --jumps` one pack. Skipped without Playwright; the WebKit devices need `npx playwright install webkit`. [Below](#the-jump-check-jumpsjs). |
| `charge-billed-kwh.test.js` | `node --test ui/tools/charge-billed-kwh.test.js`: the kWh a charger billed, entered with a charge's cost, in Chromium on the dev server: a fast charge gets its efficiency, a charge or a place can be free, the price per kWh is over them, an emptied box takes them off, and an AC charge the car measured has no such box. |
| `page-clock.js` | `atServerTime(context, origin)`: sets the browser's clock to the dev server's, whose made-up data ends at a fixed time. Used by the jump check and the tests that count days or wait for a page to stand still. |
| `check-jumps-flag.test.js` | `node --test ui/tools/check-jumps-flag.test.js`: `check.js --pack <pack> --jumps` reaches the jump check's own options (check.js and jumps.js need each other; check.js exports before it runs), and a page that is none is a usage error, not a crash. Needs no browser. |
| `health-totals.test.js` | `node --test ui/tools/health-totals.test.js`: each built-in pack's Data health in Chromium on the dev server with `--health-list-max 3` (a car with more chain gaps, dropped frames and unknown spans than its health lists; the real server lists the newest 500): the page's counts are the answer's `*_total`, not the length of the lists. Skipped without Playwright. |
| `health-some-cars.test.js` | `node --test ui/tools/health-some-cars.test.js`: Data health's Server health panel (`/system`) of every built-in pack in Chromium on the dev server, for an admin of some cars: the server gives them no counts of every car (`db`, `malloc`, `engine`, `ingest.cached_cars`, the timings: null), so Cars open, Open stores take, Cars kept in memory, the day cache, the car list's saves, Server memory and Work now are left out, never "0 of 0" or 0 and never another car's name; the admin of every car still has them (the day cache with where its limit comes from, the saves per write, the memory held and given back, what holds each car, and work the server names no car for said as itself, never "Every car"), on a computer and on a 390 px phone with nothing past the right edge; with `--allocator other` the memory says "Not available on this build". Skipped without Playwright. |
| `health-gap-reasons.test.js` | `node --test ui/tools/health-gap-reasons.test.js`: each built-in pack's Data health and Timeline in Chromium on the dev server say each reason a stretch of time is unknown in its own words: a stored log that could not be decoded (`unreadable`) and a log that names another car's VIN (`other_vin`) are not "the log failed its check", and no reason is shown as its code; the days whose stored logs could not be read, and logs the car no longer has either, are told under Missing on the server; and a live event (30 days) that overtakes the first read of a longer period is not shown in its place. Skipped without Playwright. |
| `health-left-out.test.js` | `node --test ui/tools/health-left-out.test.js`: each built-in pack's Data health in Chromium on the dev server says, per input, how many readings the server left out because they could not be right, with the time of the newest one in the car's zone (the browser is in another); no line when there were none, an event changes it in place, and it stays inside the page at 375 and 1440 px. Skipped without Playwright. |
| `scrub.test.js`, `signals-timeline.test.js` | The scrollable timeline of Signals over time and Data health (`core/scrub.js`): `scrub.test.js` tests its arithmetic (`core/scrubmath.js`: zoom around the pointer, limits, pan, pinch, ticks, band segments, min/max kept when downsampling) in node; `signals-timeline.test.js` drives it in Chromium on the dev server: drag, wheel (and a wheel while the page scrolls), sideways scroll, buttons and keys, and on a touch phone a pinch, a sideways drag and a vertical swipe that scrolls the page; requests only once the view rests. Skipped without Playwright. |
| `live-rows.test.js` | `node --test ui/tools/live-rows.test.js`: each built-in pack's Charges page in Chromium on the dev server (`--rows-every-s 2`) loads its list again on a `rows` event and draws a charge that was not there before, without loading the page again; the same while an event comes every second, as during a rebuild (the load comes a moment after the first event and is not put off by the next ones). The event stream is held until the page is ready, so the one list load before ready is counted exactly on a busy machine too. Skipped without Playwright. |
| `provisional-rows.test.js` | `node --test ui/tools/provisional-rows.test.js`: a drive or charge under way that the history has no row of yet (`pages/provisional.js`): the Overview reads no charging curve for a provisional charge and no trail for the Now's provisional drive (both answer 404 until the row is written), and reads the trail once the history's row comes; the Charges page loads again when a car begins or stops charging, not on every change of state of every car (its states start from the fleet read of each load). Needs no browser. |
| `overview-links.test.js` | `node --test ui/tools/overview-links.test.js`: in every built-in pack on the dev server, the connections overview has no row for the online map tiles or the address lookup, and its release check row links to `/settings/display#release` (what the real server sends), which opens the section where it lives now, drawn and scrolled to: `#release-check` of Settings: Server and access. `PACKS=a,b` runs only those. Skipped without Playwright. |
| `range-fallback.test.js` | `node --test ui/tools/range-fallback.test.js`: a viewer who chose ideal range, in Chromium on the dev server (desktop and phone): the Overview's battery chart and CSV take the rated range sample by sample where the car gives no ideal one (no gaps), name the line "Ideal range (rated where the car gives none)", and the CSV's Range from column says where each value came from; the Efficiency page says a car gives no ideal range only from `has_ideal_range`, never from a blank ideal factor, and its temperature table names the range its figures are of. Skipped without Playwright. |
| `overview-battery-chart.test.js` | `node --test ui/tools/overview-battery-chart.test.js`: the car overview's Battery chart (The period) in Chromium on the dev server, on a computer and a 390 px phone: no Usable line or chip; the chips Battery, Range, Battery voltage and Battery current in that order, the pack's with the period's lowest and highest in V and A (the current below 0 for a period with driving), taken from the buckets' `.min` and `.max` (a current spike put into one bucket's `.min` and `.max` is what the chip shows); the pack's plot under the battery's, as wide, inside the screen with no sideways scroll; a hover saying the voltage and current there; the Download CSV with the voltage and current each as mean, lowest and highest and no Usable; with 1 s buckets (a period of 720 s or less, sent without `.min` and `.max`), the CSV's lowest and highest the same as the mean in every row with one and the chips the means' lowest and highest; and, with no pack readings in the period, no pack plot or chips and a note saying they need the car's own logs. A chip keeps its width while the pointer crosses the chart. Skipped without Playwright. |
| `wall-connector.test.js` | `node --test ui/tools/wall-connector.test.js`: the Tesla Wall Connector in every built-in pack in Chromium on the dev server, on a computer and on a 390 px phone (iPhone 13): Settings: Integrations' page of each Wall Connector (`?conn=wall_connector:<id>`: its status with its serial number and an alert shown as a notice, the plain-HTTP / no-password / four-GETs note in the closed fold for every connector, the lifetime totals in the closed Activity, its settings' Test and a Save that says "Nothing changed." when nothing did and otherwise asks the password and sends only what changed, a connector without a place and a Gen 2 saying so, Pause asking the password again and sending it, Remove apart) and the page to add one (`?add=wall_connector`: a Test that explains a Gen 2 (`no_api`) and shows a Gen 3's firmware, part and serial number, a bad address said under its field); the car's Charging now card with the connector's amps, volts, phases and "Added from the wall" labelled "Data from the Wall Connector" (and none on a car that does not charge there); a charge's page with the energy from the wall, efficiency, losses and cost; the Connections overview's rows; the thermal foldback and hot handle notices in the bar of Data health. The connector's page (with Activity open and a Test said), the add page, the card block and the wall panel are pixel checked (`pixel.js`) and nothing is wider than the window. Also Reports: Wall Connector (`/reports/wall-connector`) for an admin and for a watch account: totals, the per-car table with "Unknown car" (and "Other cars" for an account that does not see every car), the energy and peak power charts, the sessions with an admin's car picker (`PUT .../sessions/{session}/car`) and none for a watch account, the connectors' counters, the CSV and Settings links, the connector picker and Day / Week, pixel checked on both sizes. `PACKS=a,b` runs only those. Skipped without Playwright. |
| `conn-settings.test.js` | `node --test ui/tools/conn-settings.test.js`: Settings: Integrations' page of each connection (`?conn=<id>`) in Chromium on the dev server (Instrument), for an admin who sees every car: the head (its name said once, no state, no Clear counters, no MQTT publishing pill), its Status card, its settings (led by their row of actions, with Pause and a danger Remove: the only Remove, none on a row of the Overview or All settings; removed there, the page goes back to the Overview, the row gone, except the local TeslaMate's: its page stays with the steps to add it again, and its two Overview rows say "Not set up" at once, not after the next poll), its cars, the folds and a closed Activity (with Clear counters) that reads no feed, log or broker log until it is opened; Save asks the admin's password (the broker's Save asks none); the TeslaMate form's TLS, "Allow unencrypted" and its warning, Test, Pause and Remove; a saved TeslaMate password removed only by its own button, never by a Save; the database's page leading with the catch-up, its error said once with one full stop, and its fix button and a Wall Connector's focusing the field; the old links (`?tab=details`, the section hashes, typed on the page, Back, and an Overview problem of one of several Wall Connectors) landing on the connection's page, in All settings or on the page to add one, and "What is published" opened for that link only; no sideways scroll on a phone; and an admin of some cars offered no change, with the read-only sections and their row of links. Skipped without Playwright. |
| `settings-server.test.js` | `node --test ui/tools/settings-server.test.js`: Settings: Server and access of every built-in pack in Chromium at phone size on the dev server: the CAN Bridge upload address breaks only after a slash or a colon, the certificate's names start with `localhost`, and "Make a new certificate" is not offered with `--own-certificate` nor to an admin of some cars; and the Storage panel of every built-in pack at desktop size: the categories grouped by kind, largest first, the CAN logs group opened to its categories by short name, with what compaction saved, "Compact now" with its progress and what it freed, a failed pass with the server's error, no panel for a watch account, and no more reads of the detail once the page is left; and trimming old CAN logs: off at first, what is lost said and the password asked before it is turned on or the days are fewer, how it goes on in a row that keeps its height, off without a question, and the logs list saying "Trimmed". Skipped without Playwright. |
| `rebuild_panel.test.js` | `node --test ui/tools/rebuild_panel.test.js`: Data health in Chromium on the dev server. The full rebuild is a button in the list of "Is data arriving?" with how far it is beside it, and no panel; paused (`--full-rebuild paused`) it offers Cancel, Start now and Tonight. The GPS layout fit (`--gps-fit running`) says how far it is by the work (272 of 22,402 logs is 1 %) with a time left. Past fits (`--gps-fit history`): newest first with the best layout, its errors in metres, good or weak and whether applied; a row opens to the full result; Apply asks the password again; Remove asks first; the layouts used over time; nothing wider than a phone; a watch account sees none. Skipped without Playwright. |
| `car-control.test.js` | `node --test ui/tools/car-control.test.js`: car control's pages in every built-in pack in Chromium on the dev server: nothing of it on Settings: Server and access before it is set up, no settings entry for a watch-only account, Help's link to Controls (an admin has it for every car, a watch-only account for a paired one), the question that turns a car on (the Sentry USB's own switches, the car code), a new pairing cancelled with the one before kept, and "Car commands" (the 2FA step without two-step sign-in, a step an admin asks for ticked and locked, the line that follows its box). Skipped when Playwright is not installed. |
| `account-password.test.js` | `node --test ui/tools/account-password.test.js`: the account forms of Settings: Server and access in every built-in pack in Chromium on the dev server: Add an account and Edit have a "Your password" field and send it as `confirm_password` (the server asks for the admin's own password again before every account change), a wrong one is said under that field and nothing changes, and Remove asks for it in its dialog and sends it with the DELETE. And "Change your password" beside the sessions: a wrong current password is said under its field, the right one sends `PUT /me/password`, and the new password signs in. |
| `fleet-attention.test.js` | `node --test ui/tools/fleet-attention.test.js`: "Need a look" on the Fleet page of every built-in pack in Chromium on the dev server: a silent car's row says how old its newest data is (`since_ms`), an upload that came since with older logs is said apart (never "No upload for 4 min" for data 38 hours old), and a car that never uploaded reads "for a long time", and the name an item brings is on its row with no car read for it. |
| `import-report.test.js` | `node --test ui/tools/import-report.test.js`: the Import page's report of a TeslaFi file in every built-in pack in Chromium on the dev server: the same file a second time shows its car in "Rows per car" with 0 to import and every poll skipped, as the car's own `tables.positions` says (about 40 s: the dev server's check and import take their seconds). A CAN export's import (`--can-import running`): the one under way says what it does now ("Waiting for the server"), its logs stored and that it resumed after a restart; left open while it makes no progress (no event comes), it says "No progress for" by itself once the page's and the server's clocks moved 6 minutes on (`page.clock`, `POST /__dev/advance-clock`); the seeded ones say "Resumed after a restart" (done), "Stopped: no progress for 20 minutes" and "Could not go on after a restart" (`resume_failed`, never "Resumed"); the list of imports says each in short; nothing runs past the right edge of a 390 px phone. |
| `keyboard-focus.test.js` | `node --test ui/tools/keyboard-focus.test.js`: keyboard focus in every built-in pack built on Instrument in Chromium on the dev server: a dialog opened by a button that is disabled while its request runs gives the focus back to that button when it closes, the car overview's live updates leave the focused control in place, the account menu takes the focus when it opens, keeps Tab inside and gives it back when it closes, the car switcher's key (Ctrl+K) opens no second dialog over the page finder or over the switcher, and opening the place editor, saving a place and saving a drive's purpose in the Logbook leave the focus on the page (the purpose's button in the list drawn again), never on `<body>`; one Esc closes the page finder with text typed in it; a save in a dialog that the server refuses (Settings: Server and access, Add account) leaves the focus on the dialog's button, or on the field the answer names; and each step of the first-run set-up (`--fresh`) takes the focus: a wrong code's field, the next step's heading or its first field. `PACKS=a,b` runs only those. Skipped without Playwright. |
| `reads-ahead.test.js` | `node --test ui/tools/reads-ahead.test.js`: a page opened without a warmed link (Back, Forward, another period) sends its first reads side by side, in Chromium on the dev server: with the list of cars (Statistics, Charges) or of places (Drives) held back, the other reads are asked for all the same, each once (Back to Drives or Charges reads the list as it was left, once); so are Battery's history while the chart library is held back (until the car opened last was saved, which outdates none of it), a page's module and style sheet while its car or, on the first page, the session is, and Charges' chart library; and a browser signed in at its last page takes the reads `boot.js` sent, each once (also one without the note, when the server's `Server-Timing: signed-in` says so); a drive's series and route are asked for beside the drive, and the map library once the page is ready; Integrations' Overview is ready without MQTT publishing's preview, whose parts are drawn when that page is opened. On the first page of a browser that was signed in, each page's first reads and the chart library go out while its module is held back, and nothing of the page before the preferences are in, for a signed-out browser or for an account that must set two-step sign-in up; `boot.js` asks for the module and the style sheet while `core/app.js` is held back. A drive's row or a period pressed gets the page ready while the button is still down, each address asked for once, and a finger that scrolls over a row asks for nothing. Skipped without Playwright. |
| `perf-pages.test.js` | `node --test ui/tools/perf-pages.test.js`: every page `perf/measure.js` can open (`perf/pages.js`) is a page of `ROUTES` at that address. Needs no browser. |
| `boot-files.test.js` | `node --test ui/tools/boot-files.test.js`: Instrument's `boot.js` in a made-up document: each address of `ROUTES` gives the page the router opens; the first page's module, chunks and style sheet are asked for once the core is in, once, and not with a service worker, the sheet behind `app.css`; what the address says before the first paint (a period, no frame) is what `core/pages.js` has; and `core/first-reads.js` brings no page or chart code into the core and sends a page's first reads once. Needs no browser. |
| `fonts/subset.py` | Cuts the glyphs no page can show out of the pack's fonts (stylistic sets, small capitals, fractions: more than half of each file) and checks every character against the file before: the same width and outline, plain and with each feature the style sheets use. Run once when a font changes, with `pip install fonttools brotli` in a throwaway environment: `python3 ui/tools/fonts/subset.py` (`--check` writes nothing); the files are committed, nothing of it is part of a build. |
| `fonts.test.js` | `node --test ui/tools/fonts.test.js`: only the pages the router loads the light display face for draw with it, the pages it loads the mono face for are those whose modules or style sheet use it, and the features the style sheets use are ones `fonts/subset.py` keeps. |
| `page-faults.test.js` | `node --test ui/tools/page-faults.test.js`: every built-in pack built on Instrument when something is wrong or missing, in Chromium on the dev server: a latitude or longitude typed out of range in the place editor throws nothing; a car name of one long word stays inside a phone's window; an address that is no page or no car has one `h1` and a tab title that say Not found; the empty note of a table wider than its box stays in the part in view and breaks into lines inside its own width; with no car (`--cars 0`), or before any car was opened, a menu item of a car's page opens the car switcher (which says there is no car yet, or opens that page for the car chosen) and Charges and Statistics ask for no car; Places with 200 cars asks for the drives per car of only the cars that have them, and says which car's could not be read, with Try again; and a side read answered `500` (the overview's charges, a drive's route, a charge's curve and its place's price, the logbook's rules, the cars that need a look, the drives' place filters, the trip's readings and saved trips, the place suggestions) is said as not loaded, never shown as "there is none", and so are the trip's other cars ("Only one car"), a purpose rule's place whose name could not be read (no bare id), the Battery page's consumption factor and its logged totals, and the name of a car that needs a look, while Charges and Statistics for every car show the page's error with Try again when the cars cannot be read, never "no car yet"; in Horizon and Manager the old short address `/charging` opens Charges and each section's short address opens one of its pages; and (Console too) a `#fragment` that is not valid percent-encoding throws nothing; in Settings: Cars a number its field cannot read (`1e`, `-.`) is said under the field and nothing is sent, so the stored value stays; saving a place with only a new name asks nothing about past charges, while a new price still does, and a price per kWh below 0 or above 10 (the server's limits) is said under its field and not sent; with a car and a place renamed to one long word (64 letters) no page is wider than the window, on a phone and on a computer (the name breaks, or is cut with "…" in a button, a chip or a choice); and Charges and Statistics opened for cars that are not there (`?cars=zzz`) say "None of these cars is yours to see" with a way to every car, and ask the server for none of them. `PACKS=a,b` runs only those. Skipped without Playwright. |
| `pages-use.test.js` | `node --test ui/tools/pages-use.test.js`: pages in use, in Chromium on the dev server: a filter whose list fails (Drives, Charges, Fleet) shows the error and not the rows before, while a failed live refresh keeps them; the place price editor stays until its save is answered and goes with its page; the CSV of a temperature group's drives; an answer that comes after a newer choice on Efficiency; a place priced in a currency outside the list; unsaved place edits are asked about; pins made in two tabs; two logbook purposes saved one after the other. |
| `interface-size.test.js` | `node --test ui/tools/interface-size.test.js`: every built-in pack built on Instrument at the Interface sizes a device can pick, in Chromium on the dev server: on a phone at 110 and 125 the export file's three steps and its card's lines and buttons stay inside the card and off one another; on a phone at 80 the Travel map's legend ends inside the map (it scrolls there) and its switch can still be reached; on a desktop at 80 no unit and no code text of Logbook, Software and Data health is under 10 px; on a phone at 125 Charges does not scroll sideways (its "Follows the period" button takes a second line) and the Logbook's purpose counts and the Drives' pattern figures stay in their boxes; on a phone at 80 the first-start panel's labels are not cut, the charge level labels stay in their column and no unit of the car's overview is under 10 px; on a phone at 100, 80 and 125 the charge page's "Download CSV" stands under "Power against battery %", not on it; and on a phone at 80 and 90 a tag is as high as its text, the charging week's hour and weekday labels are whole and Travel's ranks are inside their column; and on a 1280 and a 1366 px laptop at 125 Efficiency's temperature figures stay in their columns and Software's table titles are whole. `PACKS=a,b` runs only those. Skipped without Playwright. On a phone 320 to 430 px wide at every Interface size (80 to 125) nothing on the car overview's map lies over the car's marker: not the "Outside map links off" chip, the full screen button, the place card, the Map / Satellite switch, the zoom buttons or the credit, and the marker is whole inside the map. |
| `move-log.test.js` | `node --test ui/tools/move-log.test.js`: the move's log in Chromium on the dev server, on the new server's "Moving here" page (`--fresh`) and on the old server's move panel (`--move-state copying`): lines come in as the move goes, newest last and in view, each with a time; a reload shows them again; "Download log" saves them as plain text (`YYYY-MM-DD HH:MM:SS UTC`, two spaces, the words); no line holds a code, key or path; nothing is wider than a 390 px phone. `MOVE_LOG_SHOTS=DIR` also saves screenshots at 1440x900 and 390x844. Skipped without Playwright. |
| `sign-in.test.js` | `node --test ui/tools/sign-in.test.js`: signing in, in Chromium on the dev server (`--signed-out`): the sign-in screen of every built-in pack built on Instrument on a computer shows its card alone, no section links, car switcher or account menu; and in every built-in pack a signed-out visit to `/help#licences` comes back to that address after signing in, section and all (scrolled there where Help has that section), and the same when the session ends while the page is open. A tab that slept while another account signed in to the same browser starts over as that account, once; the same account, or a `/me` that fails, loads nothing again. `PACKS=a,b` runs only those. Skipped without Playwright. |
| `contrast.test.js` | `node --test ui/tools/contrast.test.js`: Instrument in Chromium on the dev server, in the light and the dark theme: the words of a tag (Preferred, driving now, estimated, Ongoing), of the AC and DC pills of the Charges list, of an unnamed version in the Software page's strip, of a Logbook purpose's total without drives, of a warning in amber (drives without a purpose, stale cars, an estimate's mark, a middling efficiency), of a problem in red and of a link or a good word in teal reach 4.5:1 against the background drawn behind them (measured on a screenshot of the element: its most common colour against the text's colour with every opacity above it). So do the labels on a fill or on the map's glass (a route's A and B pins, the primary button's label, also while pointed at), and, in a sweep, every text of every page and of the sign-in and setup screens: the page is drawn once more with its glyphs not painted, and each text's colour must reach 4.5:1 on nine tenths of the pixels behind its glyph boxes, gradients, tiles and glass included. Not swept: text of a control that is turned off, text that is covered or clipped away, an ornament hidden from screen readers (the trail's "/"), text drawn in a canvas, and menus and dialogs that are not open. The Updating tag of the Overview and of the car list too. `PACKS=a,b` runs only those. Skipped without Playwright. |
| `thermal-math.test.js` | `node --test ui/tools/thermal-math.test.js`: the readings behind the Thermal page (`thermal-math.js`, `thermal-path.js`): no reading is a dash and never a 0, psi and bar, the person's temperature unit, valves and octovalve positions known or not, the line that says what the car is doing, fluids that move only on current readings of a live view, where the cabin's air goes (nowhere while the climate is off), and the pipes' lengths. Needs no browser. |
| `app-log.test.js` | `node --test ui/tools/app-log.test.js`: the SMO app log of a car in Chromium on the dev server: newest first, with the app's starts and a 13 hour silence between the lines; the filters and the search; a stack trace opened by click and by keyboard; a message that holds HTML shown as text; new lines at once at the top of the list and behind a button further down, an opened line staying open; Download, and Delete all down to the empty state; a car without lines, a watch account, and a phone without sideways scroll. Skipped without Playwright. |
| `pi-logs.test.js` | `node --test ui/tools/pi-logs.test.js`: the logs of a car's Sentry USB in Chromium on the dev server: the files with their words and the chosen one in the address; a log newest first with a restart, a new file, missing lines and a clock that was not set between its lines; the search and the time range in the page's zone; a line that holds HTML shown as text, a long one opened by keyboard; a small file with its older versions; new lines at once at the top of the list and behind a button further down; the downloads; "Get the logs now" and its refusals; Delete all down to the empty state; a car without a Sentry USB, a watch account, and a phone without sideways scroll. Skipped without Playwright. |
| `update-offers.test.js` | `node --test ui/tools/update-offers.test.js`: the updates a car was offered: the line of each (`update-offer-words.js`), and in Chromium on the dev server the Software page's list, the Overview's word of one that went and the Timeline's entries. The page part is skipped without Playwright. |
| `link_words.test.js` | `node --test ui/tools/link_words.test.js`: the words for how good the SMO app's connection is (`link-words.js`): every state, the last signal, a state that goes on by the clock (one no longer heard is lost), what helps, how many logs wait, and why it was offline. Needs no browser. |
| `updating-tag.test.js` | `node --test ui/tools/updating-tag.test.js`: the blue Updating tag of a car that installs a software update, on the Overview and in the car list, at phone and desktop width: its version and age, under the gauge beside the cable's tag, the Software update row and the awake reason, and no tag once the word is off, too old or the car is sold, in Chromium on the dev server. Skipped without Playwright. |
| `pill-tones.test.js` | `node --test ui/tools/pill-tones.test.js`: a live, a warm, a danger and an Updating pill each have their own colour in both themes, never the grey of an unknown state, in Chromium on the dev server. Skipped without Playwright. |
| `logs-page.test.js` | `node --test ui/tools/logs-page.test.js`: the Logs page in Chromium on the dev server: from the menu, the newest lines of each log and the newest files of the Sentry USB, each button to the whole log, what is new coming in by itself, how good the SMO app's connection is and when it was offline; "Get the logs now" and a car without a Sentry USB; the way to the commands sent to the car, however late the access answer comes; a log that can't be read beside the others; a phone without sideways scroll. Skipped without Playwright. |
| `thermal.test.js` | `node --test ui/tools/thermal.test.js`: the Thermal page in Chromium on the dev server: opened from the menu and the Overview's Temperatures card, the screen in the address and the one picked last kept on the device, psi then bar remembered with the account, its readings read once when it is opened by its address and again at once when a link had warmed them, a new reading within about a second while live, still with reduced motion, asleep or when the stream stops, a car that never sent any (dashes, neutral parts), the valves and the octovalve's loops, an arrow on every stretch between two parts and in every passage of the octovalve, the coolant bottle OK or Low, the cabin air's box (the ways it goes lit, the climate off, defrost and defog, no box without its readings), a laptop (the whole drawing in the window, no word under 10 px) and a phone (an upright drawing, the list open under it, no sideways scroll). |
| `page-edges.test.js` | `node --test ui/tools/page-edges.test.js`: Instrument at the edges of what a page can be asked, in Chromium on the dev server: a link to a section of the page that is open (Help's "Questions and answers below", the footer's licences and data credits) lands below the sticky top bar; Settings: Cars refuses a sold date after today and a default price in a currency that is none (`DOL`) under their fields and sends neither; Trip and Efficiency for a period still to come are drawn empty with no request the server refuses, a period before 1970 in the address gives the usual period, and the period picker takes no day before 1970; a search of the Logbook or of Data health's signals for one word of 300 letters leaves the page as wide as the window, on a phone and a computer; Battery of a car whose pack has reported nothing (`--cars 200`, car c4) has no "(— readings)" and no "— driving, — while parked"; the car switcher of 200 cars counts the cars not sold (the header's number, from `/fleet/summary`) and its "Sold cars (n)" says where the sold ones are when they are not among the cars listed; Statistics on a server without a car has no "across 0 cars"; a Map or Satellite pick whose save the server refuses shows the server's reason and stays for the page; a page opened for the first time while the dev server is stopped says "No answer from the server" inside the app (not the browser's own error page), and Try again opens it once the server runs again. Skipped without Playwright. |
| `live-refresh.test.js` | `node --test ui/tools/live-refresh.test.js`: a live refresh (`ctx.refresh()` of `core/router.js`) in Chromium on the dev server, with a page of the test in place of Help's: the page on screen stays while the new one waits for its reads and goes once it is ready or failed (the error is on screen); `ctx.view` is the view on screen after the swap; a page that never says ready, a refresh over a refresh and leaving in between; a refresh asked for while the new page loads, or before it is on screen, waits until that page has been shown for as long as it took to come; after `POST /__dev/new-build` a refresh keeps the tab and the typed text, and the next page loads in full. Skipped without Playwright. |
| `list-superseded.test.js` | `node --test ui/tools/list-superseded.test.js`: a long list (`ui/shared/vlist.js`) loaded again before its first answer: the load overtaken, or left, is no error, and one that failed is; a chunk cancelled because the page was left is not asked for again at every frame. No browser. |
| `software-between.test.js` | `node --test ui/tools/software-between.test.js`: an update that changed no module says so on the Software page; also Software and Timeline in Chromium on the dev server with a made-up TeslaFi update known only between two readings: dated by the first reading of the new version, "between X and Y", no length and no word of fingerprints; a TeslaMate update beside it keeps its length. Skipped without Playwright. |
| `history-pages.test.js` | `node --test ui/tools/history-pages.test.js`: Timeline, Trip and Travel in Chromium on the dev server: the activity CSV of 30 days has every short drive with its own times (the strip's answer folds them), and one that fails says so; a `rows` event outside Timeline's period builds nothing again, one inside it keeps the entries loaded, in one read, and so does Back on kept answers that turn out changed; a failed "Show older entries" keeps the list and asks for the same page again; Trip offers all of 130 saved trips; Travel names too many drives only for a 400 on `max_points`; a drive with no position is named "Place not known" once. Skipped without Playwright. |
| `time-axis.test.js` | `node --test ui/tools/time-axis.test.js`: the time axis of the charts (`timeAxis` of `core/chart.js`) in Chromium on the dev server: over 2 days with grid lines less than a day apart each label has its time, so no two lines say the same; lines a day or more apart have dates. Skipped without Playwright. |
| `calendar-days.test.js` | `node --test ui/tools/calendar-days.test.js`: days and years as the calendar has them, in Chromium on the dev server: the period arrows step through whole years, also over a leap year and back to "This year"; the Wall Connector report names a bar by the day of the report's own time zone where the page is in another; Data health's link from a stored day to the timeline spans that day, also one of 25 or 23 hours. Skipped without Playwright. |
| `overview-loading.test.js` | `node --test ui/tools/overview-loading.test.js`: the Overview while it loads, in Chromium on the dev server with a made-up event stream: a `now` event that comes after the page read /now and before its charts are in is on the page once it is ready, and the next ones follow; a page opened on a /now read ahead (the pointer on its link) ends on the values of now; a car whose input gives no charge status reads "Plugged in", "Not plugged in" or "Not charging" by what is known of its cable. Skipped without Playwright. |
| `live-while-loading.test.js` | `node --test ui/tools/live-while-loading.test.js`: Battery and Timeline while they load, in Chromium on the dev server with a made-up event stream: a `now` event that comes before the page's answers is on the page once it is ready, and the next ones follow; Battery opened on an answer read ahead ends on the values of now, and is built again for a charge that changed while it loaded; Timeline takes the state now from /now, not from the older car record; a charge that ends while its own page loads has its curve read again. Skipped without Playwright. |
| `state-while-loading.test.js` | `node --test ui/tools/state-while-loading.test.js`: the car's state in the side bar and the phone's top bar, on Thermal and on the Fleet page, in Chromium on the dev server with a made-up event stream: a state heard is not put back by an older record when another page is opened, and is gone once the person signs out or the car is taken from the account; Thermal says asleep or not by the newest word, heard or read while it loads; a change that comes while Fleet loads, or between two visits moments apart, is on it. Skipped without Playwright. |
| `rows-while-loading.test.js` | `node --test ui/tools/rows-while-loading.test.js`: the pages of a car's past while they load, in Chromium on the dev server with a made-up event stream: a drive or a charge that ends while its own page loads is shown as finished, the distance heard meanwhile is on the page, a finished one is not built again by events (a drive's series and route, which may lack its end, are read once more), and one whose page failed to load is not read over and over; Travel, Trip, Logbook and Places show the rows that came while they loaded. Travel's map is up before its routes, rows neither cut the read of them off nor take drawn ones away, and rows that keep coming do not build it over and over. Skipped without Playwright. |
| `rows-redraw.test.js` | `node --test ui/tools/rows-redraw.test.js`: what the stream's `rows` events cost and bring, in Chromium on the dev server with a made-up event stream: ten logs that start or end nothing leave the Overview's charts and the Timeline alone, a charge that began, a change of the car's state or a price shows within seconds; a tab hidden for 2 minutes closes its stream and asks for nothing, and a charge added meanwhile is on the Overview and on Charges once it is looked at again (All cars is read again at once, too). Skipped without Playwright. |
| `controls-while-loading.test.js` | `node --test ui/tools/controls-while-loading.test.js`: a car's Controls page while it loads, in Chromium on the dev server with a made-up event stream: a lock, a Sentry USB that goes offline and a command sent elsewhere that come before the page's last answer are on the page once it is ready, and the next ones follow; opened on a `/now` read ahead it shows the lock of now; a stream that opens late makes it read the list of commands again; no command goes out by itself. Skipped without Playwright. |
| `qol-overview.test.js` | `node --test ui/tools/qol-overview.test.js`: small daily helps on the Overview, Controls, Signals over time, Software, Trip and Logbook in Chromium on the dev server with made-up values: the car's own charge schedule beats the guess, where the car is going and what the drive took, a button for each door, window or tyre left open or low that goes to its panel, the last charge, the way to a saved place and to the outside links, chart lines and signals kept on this device, a grey button that says why, a name ready for a trip, a rule filled in from a drive, and the release notes. Skipped without Playwright. |
| `qol-lists.test.js` | `node --test ui/tools/qol-lists.test.js`: Drives, Charges, Timeline, Battery and Places in Chromium on the dev server: "Clear filters", one kind at a time on the Timeline, the folded filters of Charges on a phone, charges with and without a price; a drive goes back to its list as it was left and a place's editor to the page that opened it; the first tap on a reading or a day shows it and the second one opens it, the ticked drives' bar stays in view; the period picker's months; the words of parked time, costs and positions. Skipped without Playwright. |
| `look-shared.test.js` | `node --test ui/tools/look-shared.test.js`: the shared look of the pages in Chromium on the dev server, upright phone and 1440 x 900: a head's facts, buttons (at the right on every wide screen, 1024 to 1920 px and a 4K screen at 125 %, however long the text) and arrows, table bars, panel heads, choices in even columns, figures and name-and-value rows, card figures on one line, chart keys, the switch's press area, the menu and car switcher with the keyboard down, the tab and period at once, sheets, scrolling, and no hover left by a tap. |
| `look-overview.test.js` | `node --test ui/tools/look-overview.test.js`: how the Overview, All cars and Thermal keep their shape while values come, go and grow, in Chromium on the dev server, phone and 1440 x 900. |
| `first-rows.test.js` | `node --test ui/tools/first-rows.test.js`: the long lists of Travel and Settings: Integrations on the dev server draw their first 15 rows until "Show all" is pressed, with the count, order, search and CSV of every row; one left open stays open on Back, a live rebuild and a save; print and Ctrl+F get every row. And the Logbook's addresses: whole in two lines, in rows of one height. Skipped without Playwright. |
| `look-lists.test.js` | `node --test ui/tools/look-lists.test.js`: Drives, Charges, Places, Travel and Logbook on the dev server: what a card says and in how little room, no table wider than its box, and no filter of Charges or Drives alone on the last row, 800 to 1920 px. |
| `look-details.test.js` | `node --test ui/tools/look-details.test.js`: Drive, Charge, Trip, Timeline, Statistics, Efficiency and Battery on the dev server, upright phone and 1440 x 900. |
| `look-rest.test.js` | `node --test ui/tools/look-rest.test.js`: Data health, Import, Software, Logs, Signals, the Wall Connector and Settings on the dev server, phone and computer. |
| `qol-touch.test.js` | `node --test ui/tools/qol-touch.test.js`: charts, forms and settings, most of them on a phone, in Chromium on the dev server: a chart's value is whole and moves nothing, a finger slid sideways reads the chart, Enter in a search box puts the keyboard away, the keys of number fields, the finder's words, a list's folded explanation, each server notice opens the panel it is about, "Change your password", "Sign in at Tesla again" only when it is needed, one trail on Import, a group's drives on Efficiency and "Show it" on Data health. Skipped without Playwright. |
| `qol-chosen.test.js` | `node --test ui/tools/qol-chosen.test.js`: what the owner chose, in Chromium on the dev server: a phone's warnings and notices are one line that opens them while errors stay open, "Usual low" and "Usual high" on Battery, the buttons to each section of Settings: Server and access, and the word "Supercharger" beside a saved place's own name on Charges, Charge and Trip. Skipped without Playwright. |
| `qol-day.test.js` | `node --test ui/tools/qol-day.test.js`: small helps for a day with the car, in Chromium on the dev server with made-up data: the Overview's banner over old data, the year of a date that is not this year's, a saved place on a phone (its name first, the bar that saves in view, a time typed without a colon), the days to reprice, a rule made with what was typed on a drive, "Charges" back to the list it came from, what a finger is told of a chart, and small words of Trip, Travel and a charge. Skipped without Playwright. |
| `qol-care.test.js` | `node --test ui/tools/qol-care.test.js`: what is said when something needs care, in Chromium on the dev server: a line while the server does not answer (not while only the live stream is down, nor on the sign-in page), since when a notice stands in the reader's own time, a new account needs a car and is told where it signs in, what a newer build changes, "Only the first day" in the period picker, the causes of no answer, "Change your password" opens its window once, what the MQTT form has not saved, and more words for the finder. Some of it waits in real time. Skipped without Playwright. |

## The page checker

```bash
node ui/tools/check.js --pack instrument                       # every page, at 1440x900 and 3840x2160
node ui/tools/check.js --pack instrument --pages fleet,drives --sizes 1280x800
node ui/tools/check.js --pack instrument --allow-missing --json > report.json
node ui/tools/check.js --pack instrument --pixel --sizes 1440x900,3840x2160,390x844@3   # pixel centred and correct?
node ui/tools/check.js --pack instrument --stable --sizes 1440x900,390x844             # still while live updates come in?
node ui/tools/check.js --pack instrument --hover                                       # still while the mouse moves?
node ui/tools/check.js --self-test                             # checks the checker
```

It starts the dev API server (`ui/devserver/serve.py --pack <pack> --port 0`) and opens each page in a new
Chromium window of each size, at device scale 1 unless the size names another (`390x844@3`). When it is done it stops the server and the browser,
also on Ctrl-C and on errors. It needs Node and the Playwright that is already installed; nothing else.

| Option | Default | What it does |
|---|---|---|
| `--pack NAME\|DIR` | (required) | A pack in `ui/packs` (`instrument`; the archived packs of `ui/archived` are not checked) or any folder with `web/`. |
| `--pages LIST\|all` | `all` | Page ids, comma separated. `all` is every page of the matrix plus `sign-in` and `setup`. |
| `--sizes WxH[@S],...` | `1440x900,3840x2160` | Window sizes. `@S` is the device scale (1 to 4): `390x844@3` is a phone, `1440x900@2` a laptop screen at scale 2. |
| `--out DIR` | `UI_CHECK_OUT`, else a new private folder in the system temp folder (`sentry-mate-ui-check-XXXXXX`, made for the run) | Screenshots go to `DIR/<pack>/`. |
| `--server-args "..."` | none | More dev server flags, e.g. `"--cars 200 --latency-ms 150 --role watch"`. |
| `--json` | off | Print one JSON object instead of the table. Progress lines still go to stderr. |
| `--allow-missing` | off | Missing items only warn; the page can still pass. |
| `--full` | off | Also a full-page screenshot at the first size. |
| `--pixel` | off | Also the pixel checks (below): fails a page that is not pixel centred and correct, and saves a screenshot with the problems outlined. |
| `--stable [SECONDS]` | off (`30` when given without a number) | Also the stability checks (below): stays on each ready page that long while the dev server sends live updates, and fails a page whose layout shifts, whose blocks move, or whose elements and loading texts come and go. |
| `--stable-fast` | off | With `--stable`: the dev server sends live values every 0.5 s and list changes every 3 s instead of every 2 s and 10 s. |
| `--hover` | off | Also the hover checks (below): moves the mouse over a grid of points, every interactive element and every chart, focuses every element that takes focus, and fails a page where anything outside what is hovered moves or changes size by more than 0.5 px. Starts the dev server with `--freeze-clock` (unless `--stable` is given too) and the browser with its scrollbars shown. |
| `--device-size N` | `auto` | The Interface size on this device (`80`, `90`, `100`, `110` or `125`): put in each window's storage before the page starts, as if picked in Settings: Display and units on that device ([`ui/shared/devicesize.js`](../shared/devicesize.js)). |
| `--fixture-matrix FILE` | `docs/parity/coverage-matrix.json` | Another coverage matrix (the fixtures use `fixtures/matrix.json`). |
| `--ready-timeout-ms N` | `20000` | How long to wait for the page to say it is ready. |
| `--idle-timeout-ms N` | `10000` | How long to wait after that for the network to go quiet. |
| `--jobs N` | `2` | Pages checked at the same time. |
| `--car`, `--drive`, `--charge ID` | from the API | Open these instead. |
| `--place ID` | none | The `places` page opens that place's editor (`/places?place=ID`) instead of the list; the list's items then count as missing (add `--allow-missing`). |
| `--base URL` | none | Check against a running real server (`https://127.0.0.1:PORT`) instead of the dev server; see below. |
| `--user NAME` | none | With `--base`: the account to sign in with. |
| `--password PW`, `--password-file FILE` | `UI_CHECK_PASSWORD` | With `--base`: that account's password. |

Exit code: `0` when every checked page passes, `1` when one fails, `2` for a usage error or when the dev
server or the browser does not start.

### Against the real server

With `--base` the checker starts no dev server. It signs in to a real `sentry-mate serve` and checks the pages
the server itself serves (the built-in packs embedded in the binary: rebuild it after changing a page).

```bash
node ui/tools/check.js --pack instrument --base https://127.0.0.1:PORT --user check-instrument --password-file pw.txt
```

- Use it only on a throwaway server with made-up data (`sentry-mate dev seed`, a build with the `dev-seed`
  feature). The server's self-signed certificate is accepted for that origin and that run only: the Node requests
  of the run trust it, and the browser windows ignore certificate errors while every other host stays blocked.
- It signs in with `POST /api/v1/session` (an account without two-step sign-in), puts the session cookie in each
  browser window, and makes the pack being checked that account's own UI pack (`PATCH /api/v1/me/preferences`
  `ui_pack`). Two checkers can run at once with an account each (one per pack).
- `sign-in` is opened without the session. It can only be checked for the pack the server shows signed-out
  browsers (the pack chosen for everyone, else `instrument`); for another pack it fails with that reason.
  `setup` is not in `all` and cannot be named: the server is set up already (check it on the dev server).
- `--server-args` is for the dev server and is refused with `--base`.

A script that builds the binary, seeds a fresh data folder, starts `serve`, makes the accounts and stops it all
again does this:

1. `cargo build -p sentry-mate --features dev-seed`, and a copy of the binary.
2. `sentry-mate init`, then `sentry-mate dev seed --days 3 --cars 2`, with `SENTRY_MATE_DATA`, `SENTRY_MATE_KEYS`
   (two folders), `SENTRY_MATE_REQUIRE_MOUNTS=0` and free `SENTRY_MATE_WEB_PORT` / `SENTRY_MATE_UPLOAD_PORT`.
3. `sentry-mate serve --bind 127.0.0.1`, waiting for `GET /health`.
4. `POST /api/v1/setup` with the code in `keys/SETUP-CODE.txt`, then `POST /api/v1/accounts` for an admin per
   pack and a watch account (header `X-Sentry-Mate: 1` on every change).
5. Waits until each car's `/health` has `logs_waiting` 0 and the car has drives and charges, prints the base URL,
   the accounts and the password, and stops the server (and removes the folder) on Ctrl-C.

### Which pages it opens

Page ids and routes are the ones in `docs/parity/coverage-matrix.json` ("pages"), for example `drives` is
`/cars/{car}/drives`. `{car}` is the first car of `GET /api/v1/cars`; `{drive}` and `{charge}` are that car's
newest drive and charge (the first item of `GET /api/v1/cars/{car}/drives` and `.../charges`). With
`--server-args "--cars 0"` there is no car, and car pages fail with "no car to open".

- **health** has two routes, `/cars/{car}/health` and `/system`, and both are opened. Its own items count
  when they are on either route; the frame items must be on each.
- **sign-in** and **setup** are screens of the app frame, not pages of the matrix. Each gets its own dev
  server, started with `--signed-out` or `--needs-setup`. They need no items, and a `401` or `404` from
  `/api` is expected there.

### The checks

Each page and size is checked in a fresh browser window, then gets a screenshot. Before the checks below (after
ready, and after the `--stable` watch) it scrolls the page down about a screen at a time to its end and back (in the
window, else in the page's tallest box that scrolls), and waits for the network to go quiet again: pages draw charts,
maps and lists below the fold only when they come near the screen (`ui/shared/lazy.js`), so this way they are all
there to be measured and photographed.

| Column | Fails when |
|---|---|
| **ready** | The page did not set `document.documentElement.dataset.ready` to its own page id within the timeout (`no`), set it to `error:<id>` (`error`), or the page could not be opened (`no load`). A value of another page id that stays for 2 s ends the wait early. After the page is ready the checker waits until no request has been open for 0.5 s; event streams do not count. |
| **missing** | An item of this page in the matrix, or an item of the frame, has no element with `data-cover="<id>"`. Hidden elements count (an item in a closed dialog is marked on the element that opens it). With `--allow-missing` this only warns. |
| **foreign** | A `data-cover` id belongs to another page in the matrix (or to `not-applicable`). |
| **unknown** | A `data-cover` id is not in the matrix at all (a typo, or an item that was removed). |
| **console** | A console error. `Failed to load resource` lines for `/api` and for other hosts are left out; they are in **api** and **outside**. |
| **page err** | An uncaught exception or rejected promise in the page. |
| **csp** | A Content Security Policy violation: an inline style attribute, a script or font from another host, a blocked fetch. Taken from the page's `securitypolicyviolation` events, from workers, and from CSP console messages. |
| **api** | A request to `/api/` on the dev server answered `400` or more, or failed on the network. The error code from the answer is shown (`501 not_built`). Requests cancelled on purpose (`ERR_ABORTED`) are not counted. |
| **outside** | A request to a host other than the dev server, for example a popup or a link opened by script. It is blocked and listed. Map tiles from `tile.openstreetmap.org` are answered with a blank 256 x 256 PNG and are not counted. Most outside requests are already stopped by the CSP and show up there instead. |
| **overflow** | The page is wider than the window (`scrollWidth > clientWidth + 1`), or an element is cut by the left or right edge of the window. An element inside a box that hides or scrolls its overflow only counts if that box is cut. |
| **small text** | Visible text is smaller than 10 CSS px: the computed font size, scaled by an SVG `viewBox` or a shrinking transform. The 5 smallest are listed with a selector. Hidden, transparent and off-page text is left out. |

| **pixel** | Only with `--pixel`: a pixel check found a problem (see "Pixel checks"). |
| **hover** | Only with `--hover`: the hovers and focuses that moved something (see "Hover checks"). |
| **shift**, **moved**, **flicker** | Only with `--stable`: the layout shift score after ready (fails above 0.01), the blocks that moved, and the elements that came and went more than once (fails on any); see "Stability checks". |

Under the table, lines explain each problem; a line shared by every size is printed once as `all sizes:`.
`note:` lines are warnings that do not fail the page: the network still busy at the end, or a script, style
sheet, font or image that came back as the pack's `index.html` (a missing file or a relative path that the
dev server's client-side routing answered).

Status per page: **PASS**, **WARN** (passes, with missing items under `--allow-missing` or with notes), or
**FAIL**. The last line counts the pages that pass.

### JSON

```text
{ pack, packDir, matrix, server: { origin, args }, opened: { car, drive, charge }, sizes, out, allowMissing,
  pass,
  pages: [{ id, url, route, pass,
    sizes: [{ size, pass, fails: [kind],
      ready: { ok, value, ms, landed, reason: null | "error" | "other_page" | "timeout" | "not_loaded" },
      loadError, missing: [id], foreign: [{ id, page }], unknown: [id],
      console: [{ text, url, line }], pageErrors: [{ message, stack }],
      csp: [{ directive, blocked, source, line, sample, worker?, message? }],
      apiFailures: [{ method, url, status, code, error? }], outside: [{ url, method, type }],
      overflow: { document, scrollWidth, clientWidth, count, elements: [{ selector, left, right, width }] },
      smallText: { count, smallest: [{ px, selector, text }] },
      pixel: null | { count, dpr, elements, texts, ms, shot,
        findings: [{ n, kind, selector, what, by, box: { x, y, w, h } }] },
      stable: null | { error } | { watchedMs, firstPaintMs, readyMs, shift, shiftBeforeReady, shiftWithInput,
        shiftSources: [{ selector, times, px }], moved: [{ selector, px, times, atMs: [ms], cause, box }], movedCount,
        toggling: [{ selector, times, first, atMs: [ms], text? }], togglingCount, late: [{ selector, h, atMs, pushed }],
        events: { now, rows, ... }, eventCount, apiRequests, cost, before, after, outlined, scrollMoved?, scrollMovedCount? },
      scrolled: null | { steps, moved: [{ selector, px }], movedCount },
      hover: null | { error } | { targets, points, charts, focused, groups, count, noise, ms, pageMs, shot,
        findings: [{ n, kind, target, x, y, count, scrolled, scrollbar, stays, moved: [{ selector, dx, dy, dw, dh, box }] }] },
      shot, fullShot, tiles, covered, notes: [text], ms, dropped? }] }] }
```

`fails` names the checks that failed (`load`, `ready`, `missing`, `foreign`, `unknown`, `console`,
`pageErrors`, `csp`, `apiFailures`, `outside`, `overflow`, `smallText`, `pixel` with `--pixel`, `stable` with
`--stable`, and `hover` with `--hover`). The report also has `pixel: true|false`, `stable: null | { seconds, pace, maxShift }` and `hover: null | { tol, grid }`. `pixel` per
size is `null` without `--pixel`, `stable` per size `null` without `--stable` (see "Stability checks" for its shape). `covered` is the number of distinct
`data-cover` ids found. Lists keep 100 entries; `dropped` counts the rest.

### What it cannot see

- Text drawn on a canvas (chart axes, map labels) is not measured.
- A CSP violation in the very first line of a worker can be missed; the worker is hooked once it exists.
- The overflow check follows parent elements; an absolutely positioned element that escapes a clipping
  parent may still be reported as cut.
- Chromium never finishes a request whose body the page does not read, so such a request stops counting
  as open 1.5 s after its answer arrives.

### Pixel checks (`--pixel`)

With `--pixel` the checker measures each page in the browser (`pixel.js`), after the other checks, and lists
every problem with the element (a selector), what is wrong and by how much in CSS px (`by`). A page with any
problem fails. Measuring takes a few milliseconds on a normal page and about 2 s on a page of 40,000 elements.
Then it outlines each listed problem on the page, with its number and kind, takes a full-page screenshot
(`<page>-<size>-pixel.png`, in `pixel.shot`) and removes the outlines again. The readable report shows the first
15 problems per size; `--json` has up to 100 (`count` has them all).

"Off" means more than 0.5 CSS px. Layout works in 1/64 px, so 0.5 itself passes.

| Kind | Reported when |
|---|---|
| `centre` | Text or an icon is off the centre of the box that centres it. Boxes that centre: a box with `text-align: center` that holds only inline content (buttons, badges, chips, table cells, empty states), checked line by line across; a flex box with `justify-content: center` (the items together, along the row) or `align-items` / `align-self: center` (each item, across the row); a grid of one cell with one child centred by `justify-*` / `align-*` / `place-*`. The box is the inside of the borders when you can see it (a background, a border all round or a shadow), else the content box. Up and down is only checked for a box you can see with one line in it, at most about twice the text's height. |
| `row` | Items in one row (flex row items, grid items, table cells, inline blocks and form fields side by side) whose tops, centres, bottoms and baselines all miss the item before by more than 0.5 px and at least one by no more than 3 px. More than 3 px is taken as meant. Table cells compare what is in them. |
| `column` | Blocks stacked one under the other in one parent whose left edges differ by more than 0.5 and up to 3 px, when their centres and right edges do not line up either (centred or right-aligned blocks are meant). |
| `fraction` | A border, or a 1 px line (a box at most 1.5 px thick with a background), has an edge or a width off a whole device pixel by more than 0.05 device px: `getBoundingClientRect() * devicePixelRatio`. Checked at the scale of the size; add a size at `@2` to check scale 2. Turned (rotated) boxes are left out. |
| `clip` | Text cut off by a box that hides its overflow (`hidden` or `clip`), partly: text cut off completely is taken as hidden on purpose. Cut with `text-overflow: ellipsis` or `-webkit-line-clamp` is meant and not reported; nor is text in a 1 px box or under `clip` / `clip-path` (screen reader text), nor text in a box that scrolls. |
| `overflow` | Text sticks out of its own box (its nearest block, inline-block, flex item or cell) when that box lets it show. |
| `overlap` | Text on other text, or on an icon (`svg`, `img` or `canvas` up to 64 x 64 px), by more than 1 x 1 px. Text in a fixed or sticky bar (a dock, a top bar) over the page is not counted: the page scrolls under it. |
| `hidden` | Text under another element: `elementFromPoint` at three points of each line finds something on top that you can see (a background at least half opaque, an image, an icon, a form field). Only in the window. |
| `scroll` | The page scrolls sideways. |

How text is measured:

- Text is the box of its words from `Range.getClientRects` (the text box of the font: ascent to descent), with
  the spaces left out, so a space at a line end never counts. Inline elements with a background, border or
  side padding count with those.
- Up and down, text is centred when its text box is centred in the box. CSS puts the text box in the middle of
  its line, but Chromium rounds the space above it down to a whole pixel: with a line height whose difference
  from the text box is odd, text sits 0.5 px high (passes); with a line height like `1.2` on an 11 px font it can
  sit about 0.6 to 1 px high, and is reported. Whole-pixel line heights avoid it.
- A text box taller than its line height counts as the line height high for overlaps; for cutting and
  sticking out up and down its extra height is slack (the glyphs still fit the line).
- Baselines (for `row`) are the bottom of the first word's text box less the font's descent (from canvas
  `measureText`, rounded to device pixels like the layout).
- An icon is the box of the element (`svg`, `img`, an inline block without text).

What it cannot see: a `::before` or `::after` in the flow (a box with one is not checked for centring), text drawn
on a canvas or in an SVG, the inside of an icon's drawing, anything under an element with `pointer-events: none`
or text with it (for `hidden`), a bar that is `fixed` or `sticky` on top of text (the page scrolls under it; not
reported), and where a designer moved something on purpose by a pixel or two to look right.

### Stability checks (`--stable`)

The owner's rule: a page you are on must not jump around, and nothing may show up, go away and come back while
live values and list changes arrive. With `--stable [SECONDS]` (default 30) the checker stays on each page for that
long after it is ready (`data-ready`) and measures in the page (`stable.js`, installed before any page script):

| Measure | How | Fails when |
|---|---|---|
| **shift** | A `PerformanceObserver` for `layout-shift` entries (what Chromium's CLS is made of): the sum of the values without recent input, from the frame after the one that painted the ready page. The nodes each entry moved are listed (`shiftSources`, with the px when the node was in the window before and after). | The sum is above 0.01. |
| **moved** | A cross-check that also sees below the window: every 250 ms the layout top (`offsetTop` up the `offsetParent` chain, so a turning spinner or a transform animation does not count) of every block-level element of at least 40 x 8 px. A block whose top moves by more than 1 px without input is listed once with the largest move, how often and when, and what came before it in the page in that step (`cause`: a block that appeared, grew, shrank or went away). Only the outermost of blocks that moved together is listed; fixed and sticky ones are left out. | A block moved. |
| **flicker** | A `MutationObserver` marks the page changed; at the next animation frame (the frame that gets painted) the checker takes the set of visible elements (by their place in the page: tag, id or first class, place among their kind) and of placeholder texts (`—`, `…`, `Loading…`, `Updating…`, `No …`, `None`, `unknown` and the like). Each element or placeholder that appears or goes away counts one change. An element that appeared once (a new row) or went away once is fine. Only the outermost of elements that changed together is listed. | Anything changed more than once: it went away and came back (data, then a loading text or an empty state, then data again), or it appeared and went away again (a spinner or `Loading…` coming back), hidden and shown again (`hidden`, `display`, `visibility`, `opacity: 0`). |
| **late** | Blocks that appeared after ready and pushed others down (the `cause` of a move). | (Shown with the moves they caused.) |
| scrolled | After the watch, the layout top of every block of the whole page before and after the page is scrolled through (see "The checks"): a part drawn on the way when it came near the screen that had no room kept for it moves what is under it (`scrollMoved`, `scrollMovedCount`). | A block moved (a `stable: moved ... while the page was scrolled through` line). |
| before ready | The shift between the first paint and ready, and both times. | Never: shown on the summary line. |
| updates | The events the page's `EventSource` got during the watch, by type (not the server's keep-alive `ping`), and its `/api` requests. | Never; a `note:` when nothing arrived at all. |

Left out on purpose: whatever is inside `svg`, `canvas` and a MapLibre map (`.maplibregl-map`), which redraw by design,
and an element marked `data-stable-ignore`. Text that only changes its value (a speed, "3 min ago") is not a flicker.
Moved blocks and flicker are watched in the window and the three window heights below it (what you see and scroll
to soon), so a page of thousands of rows costs no more than its first screens. The watch must not slow the page
down: a look that took `c` ms waits `3c` ms (flicker) or `4c` ms (moves, at least 250 ms) before the next one, and a
`note:` says so when a big page was looked at less often (`cost` in `--json` has the times).

**The pace of updates.** With `--stable` the dev server is started with `--rows-every-s 10`: besides the live values it
always sends every 2 s (`now` events), every car gets a `rows` event every 10 s as if a drive or charge had started
or ended, so the pages load their lists again during the watch. `--stable-fast` makes it `--sse-interval-ms 500
--rows-every-s 3`. `--server-args` come after these, so they can change them; `--freeze-clock` is refused (nothing
would change). Against a real server (`--base`) the pace is the server's own.

**Screenshots.** Per page and size: `<page>-<size>-stable-before.png` (at ready), `-stable-after.png` (at the end of
the watch) and, when something moved or flickered, `-stable-outlined.png`: the whole page with the moved blocks (red,
`moved`) and the toggling elements that are on the page at the end (purple, `flicker`) outlined and numbered.

The readable report adds the columns **shift**, **moved** and **flicker**, a `stable:` line per problem (up to 8 of
each kind per size; all of them, up to 100, in `--json`) and a summary line per size: how long it watched, the events
and requests that arrived, the first paint, ready, and the shift before ready.

```text
FAIL  drive  /cars/c1/drives/9007200254742142
  size       ready  ...  shift  moved  flicker
  1280x800   yes    ...  0.000  0      5
  all sizes: stable: flicker main#view > section.card > div.box > p.loading appeared and went away again (27 changes, at 0.1, 0.4, 0.6 s)
  all sizes: stable: flicker main#view > section.card > p.badge went away and came back (27 changes, at 0.1, 0.4, 0.6 s)
  1280x800: watched 7 s: 29 now, 6 rows, 0 /api requests; first paint 104 ms, ready 233 ms, shift before ready 0.000
```

What it cannot see: a flash shorter than one frame (never painted, so never seen), a change inside a canvas or svg,
a block that moves and comes back between two 250 ms samples (the layout shift entries still see it when it was in
the window), and movement inside a box that scrolls (its scroll position is not counted).

### Hover checks (`--hover`)

The owner's rule: moving the mouse over a page must not move the page. Hover and focus may change only colour,
opacity, shadow and transform, never a width, height, margin, padding, border width or font weight; a tooltip or a
chart's crosshair label sits in an overlay (absolute or fixed, out of the flow) and never takes room; a scrollbar
never comes or goes because of a hover (the page's scroller has `scrollbar-gutter: stable`). With `--hover` the
checker, on each ready page (`hover.js`):

1. moves the mouse outside the window and takes the box of every element in the window and half a window above
   and below it (`getBoundingClientRect`; inside `svg`, `canvas` and a MapLibre map only their own box);
2. moves the real mouse (Playwright) to each target: every interactive element whose middle is in the window and
   not under something else (links, buttons, fields, `summary`, `label`, rows and header cells, anything with a
   `title`, a `tabindex`, a role such as `button` or `tab`, or a pointer cursor; at most 4 of one kind, such as a
   row or the cells of a column), 10 points across each chart (`svg`, `canvas`, uPlot, map) at 35 % and 70 % of
   its height and the marks of an svg chart that react to the mouse, and a grid of 10 x 6 points over the window;
   then focuses each target that takes focus (`focus({ focusVisible: true })`), and lets it go again;
3. after each move compares every box with step 1 and lists the elements that moved or changed size by more than
   0.5 CSS px, only the outermost of those that moved together;
4. when something moved, moves the mouse away again: the page must be back as it was in step 1 (else the page
   changed by itself, and step 1 is taken again), and the same hover must move it again. Only then it counts.
   A page that is not back as it was after three tries in a row counts too (`stays`: the hover moved it for good,
   for example by scrolling it a pixel each time);
5. scrolls down by 0.9 of a window and does it again, up to 6 windows down. The scroller is the document, or the
   box that fills most of the window when the document does not scroll (Pebble's `.scroller`).

| Not counted | Why |
|---|---|
| The hovered (or focused) element and what is inside it | It may change its own look; what is around it may not move. |
| An element hidden (opacity 0 or visibility hidden) with the mouse away or on it, or out of the flow and hidden with the mouse away, with `pointer-events: none`, with `role="tooltip"` or marked `data-hover-overlay` (and what is inside it) | An overlay: it takes no room. |
| An element under a transform that the hover changed | Transforms are allowed. |
| An element whose text the hover changed (a readout) | Its own box follows its text; the elements around it still count, so a readout needs a box of its own size (a fixed width, or `flex: 1` with an ellipsis). |

The page scrolling, or the page's scroller (or the window) changing its inner width or height, is reported too ("a
page scrollbar came or went"). While it runs, transitions end at once (so the hover's last state is measured) and
what only paints is left out (blur behind glass, filters, shadows, gradients: at 4K they made each mouse move wait a
quarter of a second); both come back afterwards. Then, when something moved, a full-page screenshot with the moved
boxes outlined and numbered (`<page>-<size>-hover.png`, in `hover.shot`).

Playwright hides the scrollbars of the browser it starts; with `--hover` they are shown (15 px), as in a desktop
browser, so a scrollbar that a hover brings in takes room as it would for a person.

```text
FAIL  drives  /cars/c1/drives
  size      ready  ...  hover
  1280x800  yes    ...  35
  hover: 1. hover on main#view > section.card.bad > div.row:nth-of-type(1) > button.btn.bold:nth-of-type(1) (71, 143) moved main#view > section.card.bad > div.row:nth-of-type(1) > button.btn:nth-of-type(2) (x +1.09 px)
  hover: 6. hover on main#view > section.card.bad > p:nth-of-type(2) > span.low (97, 576) moved body > header.frame (width -15 px), main#view (width -15 px); a page scrollbar came or went
```

`hover` in `--json`: `null` without `--hover`, `{ error }` when it could not run, else `{ targets, points, charts,
focused, groups, count, noise, ms, pageMs, truncated?, shot, findings: [{ n, kind: element | point | chart | focus,
target, x, y, count, scrolled, scrollbar, stays, moved: [{ selector, dx, dy, dw, dh, box }] }] }`. `count` is every hover
that moved something; `findings` keeps one per kind of target and what it moved (up to 100). A page stops being
hovered after 240 s (a `note:` says so).

What it cannot see: a hover that only acts after a delay longer than one frame, what is drawn inside a canvas or
svg, an element out of the window or inside a box that scrolls it out of view, elements more than half a window
away from the window, and a non-interactive element that changes on hover where no grid point falls.

## The jump check (`jumps.js`)

A page must not move under the reader: not while it loads (its parts coming in one by one, the notices bar, the
footer), not while it is scrolled (charts, maps and lists drawn as they come near, live updates of what is above the
screen), and not when it is opened again from kept answers. On a phone this is what makes a page unusable.

```bash
node ui/tools/jumps.js                                   # every pack, page and device
node ui/tools/jumps.js --packs instrument --pages car,drives --devices iphone-15
node ui/tools/check.js --pack instrument --jumps            # the same for one pack
node --test ui/tools/jumps.test.js                       # as a test (JUMPS_PACKS, JUMPS_PAGES, JUMPS_DEVICES)
```

It starts the dev server per pack (live values every 2 s, a `rows` event every 10 s, every answer 60 ms late) and opens
every page of the matrix in a fresh window of each device: `iphone-15` and `iphone-13-mini` (WebKit, Playwright's
device descriptors: Safari's engine and a touch phone's viewport), `phone-chromium` (390x844 at scale 3, mobile
emulation) and `desktop` (1440x900). In WebKit scroll anchoring is off (`overflow-anchor: none`): Safari on iOS has
none, so a block above the screen that changes its height moves what is on screen (Chrome keeps its own, as on Android
and desktops). In each window it:

1. loads the page and waits until it says it is ready, then 1.5 s more (live updates arrive);
2. scrolls down a screen at a time (0.7 of it, 300 ms apart) to the end, and back up;
3. opens Help inside the app and comes back (the page is drawn from kept answers, then from the fresh ones), and
   scrolls down again.

From before the page's first script to the end it watches each animation frame: every block of the page (by its path
from `<body>`, so a block drawn again in its place is the same block), where it is on screen and its height, and where
the box that scrolls (the window, or a pack's own scrolling box) is scrolled and how much of that the check did itself.
Blocks that show nothing (no text, background, border, picture or control of their own), blocks as tall as the screen
that cover it before and after, and what moves within 500 ms of the check's own taps do not count, as in the layout
shift score. A page fails when:

| Fails | When |
|---|---|
| **score** | The jump score is over 0.02: for each frame, the part of the screen whose blocks moved on screen (less what the check scrolled), times how far they moved as a share of the screen's height, summed over the visit (how the layout shift score is made). In Chromium the browser's own layout shift score (every `layout-shift` entry without recent input) counts too. |
| **above** | A block wholly above the screen changed its height while the page was scrolled. |
| **scrolled** | The box scrolled by itself, by more than 1 px, and what is on screen moved with it (a list cut back to its first page, a part emptied and drawn again, a `scrollIntoView`). A scroll that keeps what is on screen in place, such as the page's own scroll anchoring, is not a jump. |

The report names, for each move, the block that moved, by how much, in which step, and what came in, grew, shrank or
went away above it in the same frame. Exit code 0 only when every visit passes.

How a page stays still:

- **The first draw in one go.** The router builds a page drawn for the first time in an invisible box while the view
  shows the loading skeleton, and puts it in place when the page says it is ready (at most 3 s), as it already does for
  a live refresh: its parts come in one by one off screen, not under the reader.
- **The notices bar first.** The first page of a visit waits for the notices (at most 1.5 s) before it shows its
  skeleton, so the bar never pushes a page down.
- **The footer below the fold.** The view is at least a screen high (`100svh`), so the footer never starts on screen.
- **Room kept.** A chart, a map or a list drawn when it comes near has its final height from the start (CSS), and a
  value that changes keeps its width and height (tabular figures, a reserved line).
- **Lists keep their length.** A live refresh asks for as many rows as are shown; a window list swaps its rows in
  place.
- **Scroll anchoring of the page's own.** Safari on iOS has none, and can lay a page out in the middle of a swap and
  scroll it up to fit: `shared/dom.js` `holdScroll()` (called by `replace()` and the routers' and tables' swaps) notes
  the block in the middle of the screen before a part on the page is swapped, and scrolls by as much as it moved, before
  anything is painted.
- **Icons as shapes, not `<use>`.** Safari lays the page out while a part with `<use>` icons is taken out of it.
- **The whole-pixel snap on phones** leaves column widths, and the widths of boxes whose edges do not show, as the CSS
  gives them: a later snap that rounded them by a fraction of a pixel re-wrapped a line of text after the page was
  painted.
- **Small viewport units.** Heights in `svh` (or `lvh`), never `dvh`: `dvh` changes while Safari's toolbars come and
  go as the page scrolls.

## The scroll check (`scroll.js`)

```bash
node ui/tools/scroll.js                                  # every pack, the key pages, at 3840x2160@1 and 1920x1080@2
node ui/tools/scroll.js --packs instrument --pages health --sizes 3840x2160@1
node ui/tools/scroll.js --packs instrument --add-style '.map{display:none}'   # which rule makes painting slow?
node ui/tools/scroll.js --json > scroll.json
node --test ui/tools/scroll.test.js                      # the same as a test, at 1920x1080@2
```

Made for a report of a page that scrolled with only its scroll bar moving, then jumped: the browser had no time to
draw while it scrolled. For each pack it starts the dev server with `--rebuild-running --sse-interval-ms 500
--rows-every-s 1` (a rebuild that never ends: Data health says "Drives and charges are being rebuilt" and reads
itself again, every featured car gets a `rows` event every second, live values come every 500 ms), opens each page,
waits for it to be ready, then turns the wheel down the page and back up (`--steps` 30 each way, `--step-px` 100,
`--step-ms` 50 apart). It records in the page the time between animation frames and the long tasks
(PerformanceObserver `longtask`), and a DevTools trace of the scroll: the longest main-thread task and what took its
time, and the time spent painting and rastering.

| Option | Default | What it does |
|---|---|---|
| `--packs LIST\|all` | `all` | The packs. |
| `--pages LIST` | `health,car,drives,charges,statistics,settings-server,logbook` | Page ids, as in `check.js`. |
| `--sizes WxH@S,...` | `3840x2160@1,1920x1080@2` | Window sizes in CSS px at device scale S: both defaults are a 4K screen (at 100 % and at 200 %). |
| `--max-frame-ms N` | `50` | A page fails with a frame longer than this (half a ms of slack: three 60 Hz frames read 50.1 ms). |
| `--again N` | `1` | A page with a frame over the bar is scrolled again up to N times and fails only when it is over it every time: a real stall repeats, while one late frame once can be the machine (another process took the CPU). Its line names the earlier longest frames. `0` fails it at once. |
| `--quiet-server` | off | No rebuild and normal live values (the dev server's defaults). |
| `--server-args "..."` | none | More dev server flags. |
| `--add-style CSS` | none | Adds CSS to each page before the scroll (the page's Content Security Policy is set aside for it). |
| `--trace DIR` | none | Saves each scroll's trace (open it in the DevTools Performance panel). |
| `--json` | off | One JSON object with every page's numbers. |

The browser draws in software here (no GPU), so painting costs more than on most desktops: a page that keeps its
frames under 50 ms here has room to spare on a graphics card. Results: [docs/plans/performance.md](../../docs/plans/performance.md#scrolling).

## Fixtures and the self-test

`fixtures/pack-ok`, `fixtures/pack-bad` and `fixtures/pack-pixel` are tiny packs on the dev server, with their
own small matrix (`fixtures/matrix.json`). The ok pack passes every check, with a map tile, an open event stream and an
expected `401` on the sign-in page. The bad pack breaks each check on purpose (its `app.js` lists which page
breaks which). Check one by hand:

```bash
node ui/tools/check.js --pack ui/tools/fixtures/pack-bad --fixture-matrix ui/tools/fixtures/matrix.json \
  --pages fleet,drives,drive,charge,health,sign-in,setup --ready-timeout-ms 3000
```

`fixtures/pack-stable` is for `--stable`: on `fleet` live values change in place, a list is drawn again in one go
on `rows` events, a spinner turns and a map pin and a chart redraw, and nothing may be reported; on `drives` a block
comes in above the list 1 s after ready and grows with every event (layout shift, moved, late); on `drive` every
event swaps the list for `Loading…` for 300 ms and hides a badge (flicker, nothing moved).

```bash
node ui/tools/check.js --pack ui/tools/fixtures/pack-stable --fixture-matrix ui/tools/fixtures/matrix.json \
  --pages fleet,drives,drive --sizes 1280x800,390x844@3 --stable 6 --stable-fast
```

`fixtures/pack-hover` is for `--hover`: on `fleet` hover and focus change only colour, shadow, transform and
opacity, a chart's tooltip is an overlay and its readout has a fixed width, and nothing may be reported; on `drives`
a button turns bold, a row's padding grows, an edit icon takes room, a chart puts its tooltip in the flow, a box gets
a scrollbar, a tooltip makes the page longer than the window (a page scrollbar) and a field's border grows on focus,
and each must be reported.

```bash
node ui/tools/check.js --pack ui/tools/fixtures/pack-hover --fixture-matrix ui/tools/fixtures/matrix.json \
  --pages fleet,drives --sizes 1280x800 --hover
```

`fixtures/pack-pixel` has the same small cases twice: right on `fleet`, off on purpose (mostly by 1 px) on
`drives`; its `app.js` and `app.css` say which case breaks what. Every size in it is a whole pixel.

```bash
node ui/tools/check.js --pack ui/tools/fixtures/pack-pixel --fixture-matrix ui/tools/fixtures/matrix.json \
  --pages fleet,drives --sizes 1280x800,390x844@3 --pixel
```

`node ui/tools/check.js --self-test` checks the ok and bad packs at two sizes and asserts that the ok pack passes
and the bad one reports every kind of failure, then that `--allow-missing` turns a missing item into a
warning, then checks the pixel pack with `--pixel` at 1280x800 and at 390x844@3 and asserts that the right
cases report nothing and each case off by 1 px is found, with how much, then checks the stable pack with `--stable 6
--stable-fast` and asserts that live updates arrived, the still page passes, and the jumping and the flickering
pages fail with what moved (how far, why, the late block) and what came and went (how often), then checks the hover
pack with `--hover` and asserts that the still page passes and each case on the moving page is found with what moved. It prints one line per assertion and exits `0` when all hold.
