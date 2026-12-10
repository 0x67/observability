# Benchmarks for observability-core

`cargo bench -p observability-core --bench hot_path --features flush-tokio` times each hot-path
call and prints batch means in ns per call (1,000 calls per batch, or 1 for the drain and merge
rows). The numbers below come from an Apple M4 Pro on macOS 27.2.1 with rustc 1.100.1 in the
bench profile. Base is `observability-core` 0.4.1, the API without stages; stages is this
release, where the rows without a stage count record into one stage. Base and stages ran in turn
on the same machine, and each cell shows run 1 / run 2.

| Row                             | Base p50          | Base p99          | Stages p50        | Stages p99        |
| ------------------------------- | ----------------- | ----------------- | ----------------- | ----------------- |
| drain, 1 live slot              | 1,167 / 1,083     | 3,251 / 2,000     | 1,375 / 1,083     | 3,875 / 2,085     |
| drain, 8 live slots             | 13,255 / 13,711   | 20,303 / 19,503   | 13,839 / 13,839   | 21,471 / 22,015   |
| drain, 64 live slots            | 90,815 / 91,263   | 135,551 / 135,039 | 92,095 / 90,431   | 138,367 / 130,623 |
| drain, 1 slot x 8 stages        | n/a               | n/a               | 11,631 / 11,751   | 13,335 / 13,591   |
| drain, 8 slots x 8 stages       | n/a               | n/a               | 89,343 / 89,535   | 133,759 / 130,623 |
| drain, 64 slots x 8 stages      | n/a               | n/a               | 703,999 / 705,023 | 932,351 / 947,199 |
| `metrics_enabled`               | 0.25 / 0.25       | 0.29 / 0.38       | 0.25 / 0.25       | 0.29 / 0.33       |
| `record_latency_ns`             | 2.12 / 2.12       | 2.54 / 2.62       | 1.92 / 2.00       | 2.33 / 2.42       |
| `count_msg`                     | 0.88 / 0.96       | 1.17 / 1.25       | 0.71 / 0.71       | 0.92 / 0.88       |
| `should_sample`                 | 0.75 / 0.75       | 0.92 / 0.92       | 0.75 / 0.75       | 0.96 / 0.88       |
| `merge_local`, idle             | under 42 (1 tick) | 42 / 42           | under 42 (1 tick) | 42 / 42           |
| `merge_local`, 1 pending        | 1,167 / 1,250     | 1,625 / 1,542     | 1,250 / 1,292     | 1,667 / 1,666     |
| `record_latency_ns`, 8 stages   | n/a               | n/a               | 1.96 / 2.00       | 2.46 / 2.46       |
| `count_msg`, 8 stages           | n/a               | n/a               | 0.75 / 0.75       | 0.92 / 0.96       |
| `merge_local`, 8 pending        | n/a               | n/a               | 10,087 / 10,215   | 12,583 / 12,215   |

The 8-stage rows use eight stages. `record_latency_ns` and `count_msg` move to the next stage on
each call. `merge_local, 8 pending` hands off one sample in each stage. The 1-stage rows run
before the 8-stage rows, while the main thread has used only one stage. Each drain row refills
every live slot with one sample per stage before the timed drain. A drain then reads one
histogram per slot and stage: 512 for the 64-slot, 8-stage row, at about 1.4 us each, the same
as the 64-slot, 1-stage row. `record_latency_ns` records `1_000 + (i & 1023)`, so about 8 consecutive
samples increment the same histogram count.

On the repository's pinned rustc 1.88.0, the same runs give `record_latency_ns` 4.46 / 4.96 ns
at base and 4.25 / 4.25 ns with stages, and `count_msg` 1.12 / 1.25 ns at base and 2.25 / 2.25
ns with stages. Rust 1.88.0 takes about 2.3 ns longer to reach a thread-local that has a
destructor. At base only `record_latency_ns` reached that thread-local. With stages, `count_msg`
reaches it too, because a stage's count is kept in the same thread-local as its samples.

The churn case runs 40 rounds of 50 short-lived threads that each record one sample and merge,
with one drain per round. Resident memory grew by 128 and 128 KiB at base and by 96 and 64 KiB
with stages, and the last drain took 59 and 61 us at base and 62 and 62 us with stages.
