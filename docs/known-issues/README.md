# Known issues

## Map is typed as a placeholder object (checker defect, not fixed)

In project mode, `Map<string, number>` is typed as an object with only `@@iterator`, `entries`,
`keys` and `values`. Calling `m.get("a")` reports `TSR1202 Property 'get' does not exist`. The
side-effects layer therefore cannot classify `get` on a `Map`. Repro: a `Map` parameter with
`m.get(...)`. The layer test `a_method_call_on_a_map_is_classified_from_its_type` fails for this
reason.
