# Native CPU standard embedding pilot

This is a stacked follow-up to [#152](https://github.com/th3raid0r/u-forge.ai/pull/152)
at `b7d2b51b5ac604b9583abfbb3131ed2c2e263568` (Refs #112, #113).

The pilot must keep the chat-only default and the private, offline launcher.
An explicit standard CPU embedding request is separate from the chat opt-in.
The model, CPU load profile, and space identity must be verified before
publishing a lane; lack of compatible evidence leaves vectors and keyword
search alone. No Rig, HQ, reranking, speech, external endpoints, accelerators,
or concurrent semantic work is qualified here.

The #146 transport's server-exclusive claim is the physical boundary, but is
not sufficient for Settings persistence: the #152 first-send policy slot
must account for embedding readiness, active dispatch and trusted drain too.
The new lane must use both boundaries, including its partial tail and any
fallback requests. A logical cancellation is not proof that backend work
has stopped.
