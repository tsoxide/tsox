# Known issues

## Map is typed as a placeholder object (resolved upstream in newtypes 0d29fc11)

In project mode, `Map<string, number>` is typed as an object with only `@@iterator`, `entries`,
`keys` and `values`. Calling `m.get("a")` reports `TSR1202 Property 'get' does not exist`. The
side-effects layer therefore cannot classify `get` on a `Map`. Repro: a `Map` parameter with
`m.get(...)`. The layer test `a_method_call_on_a_map_is_classified_from_its_type` fails for this
reason.

## filter() result is typed as a type parameter (resolved upstream in newtypes 0d29fc11)

For `words.filter((w) => w.length > 3).map((w) => w.trim())`, tsox reports
`TSR1202 Property 'trim' does not exist on type 'T'`. The result of `filter` is typed as an
unresolved type parameter. Repro: the stress program in the layer's callback tests.
