# Data model

No persisted layout changes. A held candidate has a received prefix and an optional retained
suffix. Only the prefix has public batch indices. At settlement a group is released, remains
held, or is refused. Refused growth leaves the old payload in place.

A collision has an index, two row keys, claim clocks and displaced cells. A merge maps
the losing key and its original values to the final survivor. An ordinary clear and its
conflict share one local stamp. A join uses a non-key value to represent membership.
