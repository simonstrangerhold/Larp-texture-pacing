# Texture Drain Batching and Per-Frame Upload Budget

This note documents the texture-upload submission path in the layer: how queued
texture copies are drained into submission queues, how that work is chunked, and
how a per-frame budget keeps a large streaming burst from monopolizing the submit
thread. It is intentionally implementation-level and does not name any title,
asset, or local path.

## What the path does

The texture owner queues copy operations as they are discovered. The submit
thread drains that queue and records the copies into command lists before the
frame's main work. On a streaming burst, draining the whole queue in one
submission can produce a long `texture_send` call and a corresponding frame
hitch. The GPU may still have work queued, but the CPU submit thread is blocked
inside the submission path.

The queue is ordered by event. A drain takes a prefix of that order, so partial
drains preserve the order in which uploads became ready. Deferred uploads stay
in the queue with their `Late` state intact; a later drain can read them with
the same copy path as an immediate drain.

## Optimizations

### 1. Bounded chunk submission (`LARP_TEXTURE_SEND_BATCH_SIZE`)

`texture_drain` copies the drained uploads in chunks of N. Each chunk gets its
own command list, resource barriers, and submission; the list is leased back to
the pool before the next chunk is built. A burst therefore becomes several
smaller submissions instead of one oversized submission.

- Default: 8.
- Diagnostic logs used 2 and 4.
- This bounds the number of uploads per submission, not the total per frame.
  A single chunk can still be long if its uploads are large; the batch size is
  not a bound on the worst single call.

### 2. One card-clock signal per drain

The card clock is signaled once after the whole drain, behind every chunk, rather
than once per chunk. This is a diagnostic clock signal, not a lifetime fence:
each command list is still leased and retired by its own submission, and list
lifetimes are unchanged. The change removes a lock and notify per chunk and
prevents per-chunk signals from distorting idle-stretch measurements.

The same change adds the `record: barriers` and `record: ExecuteCommandLists`
sub-timers, which split the old `texture_send` / `host call` lump into barrier
recording and the submission call itself.

### 3. Per-frame upload budget (`texevents.rs`)

`texevents::take` now selects a prefix of the queue under the frame's budget:

- `LARP_TEXTURE_SEND_MAX_PER_FRAME` (default 16): maximum uploads popped per
  frame. 0 disables the count limit.
- `LARP_TEXTURE_SEND_MAX_MB_PER_FRAME` (default 32): maximum upload memory,
  in MiB, popped per frame. 0 disables the byte limit.

The budget resets when the frame clock advances. Only the selected prefix is
read and detiled; the rest stay queued in event order for later frames. The
queue's counted upload bytes (`q.bytes`) are reduced by the counted bytes of the
taken prefix, so the upload-memory bound remains correct. A single upload larger
than the byte cap is taken alone, so the queue always makes progress.

Deferred uploads are not dropped or leaked: they keep their `Late` state and are
drained by a later frame. Released uploads remain safely handled as dropped
entries. The per-frame spend is updated on the partial take, so a burst is spread
over frames instead of being drained in one submission.

These captures measure the batch-size change. The per-frame budget is a newer
guardrail and needs its own A/B (`16/32` versus `0/0`) before a FPS claim is
attached to it.

### 4. Slot-hold protection

Descriptor slots are the reason a partial drain is safe. When a slot would show
a texture whose copy has not been drained, the layer keeps the previous texture
(or leaves the slot null) until the copy is ordered ahead of every submission
that can read the slot. The judgement uses the copy's first submission number
and the host's finished-submission count, so a deferred upload is not exposed
before it executes. A slot that already shows the same texture keeps showing it
until the new copy is ordered. This protects descriptor-based reads while the
queue is partially drained.

## Recommended settings

Start with the values used by the batch-4 diagnostic captures:

```bat
set "LARP_TEXTURE_SEND_BATCH_SIZE=4"
set "LARP_TEXTURE_SEND_MAX_PER_FRAME=16"
set "LARP_TEXTURE_SEND_MAX_MB_PER_FRAME=32"
```

Defaults if the variables are unset: batch 8, count 16, bytes 32 MiB. Set either
budget variable to 0 to remove that dimension's limit; 0/0 restores the
unlimited behavior. Keep the per-frame budget on while testing; it bounds
submission work, not upload correctness.

A minimal launcher snippet (launch the layer exactly as you normally do; these
variables are inherited):

```bat
@echo off
setlocal
set "LARP_TEXTURE_SEND_BATCH_SIZE=4"
set "LARP_TEXTURE_SEND_MAX_PER_FRAME=16"
set "LARP_TEXTURE_SEND_MAX_MB_PER_FRAME=32"
rem Launch the layer with your normal command; the variables above apply.
endlocal
```

A/B suggestions:

- Batch 2 vs 4 at the same frame cap and scene to isolate chunk size.
- Budget 16/32 vs 0/0 to isolate the per-frame cap. If submit spikes fall but
  texture latency or pop-in appears, raise the budget; if the queue still
  produces long submits, lower it.
- The batch size and the per-frame budget are separate knobs. A small batch with
  an unlimited budget can still drain many uploads across many chunks in one
  frame; the per-frame cap is what bounds the frame total.

## Measured results from the 30 fps captures

Hardware for these captures: Ryzen 7 5800X3D, RX 9070 XT, Windows 4K diagnostic
logs. These are the three 30 fps diagnostic captures used for the batch
comparison. Durations and counts are as logged; `WAIT` is the
`WAIT landings/card` stage.

```
capture           duration   WAIT entries  WAIT total  >100ms windows  >=250ms windows
earlier A         53.7 min   408           2868.3 ms  33              9
batch-2 capture   49.0 min   42            49.8 ms    6               3
earlier B         20.9 min   199           1322.2 ms 15              5
```

Derived per-minute values for the earlier-A to batch-2 comparison:

- `WAIT` total: 53.41 ms/min -> 1.02 ms/min (98.1% lower).
- `WAIT` entries: 408 -> 42 (89.7% fewer).
- Windows >100 ms: 0.6145/min -> 0.1224/min (80.1% lower).
- Windows >=250 ms: 0.1676/min -> 0.0612/min (63.5% lower).

These captures do not isolate the per-frame budget. The batch-2 capture is the
closest batch comparison; the other two are earlier baselines. Scene coverage,
session length, and the `WAIT landings/card` load differ between captures, so
treat the table as a directional comparison, not a controlled A/B.
