# P1-7 — cleaner seams: shared `nagent_support::rest`, `nagent-llm` extract, `ToolLoopCtx`, slim voice image

> **Superseded** by `.kilo/plans/1797281405596-consolidated-global-plan.md`
> (§4.1 / §3.3 for the one remaining item). Everything else in this plan
> is done and has been deleted from this annex; the full original is in
> the git history.

## Open: D2 — whisper worker pool (optional, M)

The single-mutex serialization in `stt-core/src/whisper_backend.rs`
becomes a small pool; the voice service stays stateless + JWT-gated +
concurrency-capped. Tracked as consolidated plan §4.1 (D2) / §3.3.

## Open question

Is the whisper worker pool worth it before the trust-zone split
(consolidated plan §7 item 4)? (Recommend: yes if the mutex is
measurable in the voice e2e timings; otherwise defer.)
