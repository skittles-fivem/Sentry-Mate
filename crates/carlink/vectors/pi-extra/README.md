# Pi-only test cases

The Sentry USB Pi's own extra cases go here, one JSON file per topic, in exactly the format of the normative files
in `..` (`{file, contract, sections, about, fixtures, cases: [{name, op, in, out}]}`) and with the op names of
`../README.md`. They reach Sentry Mate through a Sentry Mate PR that copies the Pi repo's files here; Sentry Mate's
`tests/vectors.rs` (`pi_extra_vectors_pass`) then runs every case here as well. This folder (and `SOURCE`) is outside
the Pi CI's check that copied files equal the Sentry Mate commit. A case
whose `out` Sentry Mate computes differently is raised as a question on the spec; neither side changes its answer
to match until the question is settled.

Cases that need Pi-only inputs with no Sentry Mate op (for example read timings with `need_bcs`/`need_drive`
beyond the `fresh` op) stay in the Pi repo's own tests, not here.
