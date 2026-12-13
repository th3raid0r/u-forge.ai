# Fabric admission: staged core integration

The [topology adapter](lemonade-topology.md) currently proves only a
server-exclusive claim. Different endpoint URLs are not evidence of disjoint
hosts. Keep one admission owner above the serving queue generations and do not
use a target, a provider, or a queue handle as an independent admission domain.
Routing admission is separate from model residency and the chat profile lock.

The initial slice adds a reusable core boundary, not production activation.
A cancelled or dropped request is not proof of backend idle: if work may have
been sent, keep the claim until confirmed quiescence or fence conflicting work.
Reconnect, queue replacement, elapsed time, and ordinary ready/resident health
snapshots do not clear that fence.

The 25 ms added-stream-stall target and 50 ms aggregate search/stream allowance
are **not** request timeouts. No conflicting user search overlaps generation
without calibration. A confirmed paused parent can instead authorize its own
awaited child without giving unrelated work access to its reservation. Transport,
profile/residency checks, and caller wiring remain separate integration work.
