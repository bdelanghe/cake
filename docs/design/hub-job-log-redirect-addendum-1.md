# Addendum 1 to the cake hub job-log redirect design (bdelanghe/cake#449), 2026-12-20

This answers Codex's REFUSE of the design at e9a122733742e054f60ce1a797ee8326853e81a5. docs/design/hub-job-log-redirect.md is frozen and unchanged; where the two differ, this addendum wins. Design only: nothing is built before Bobby's sign, and Basis has inline approve.

## Codex's verdict, verbatim (/Users/bobby/.local/state/land-queue/verdicts/codex-verdict-cake449-e9a1227.md)

"**May:** The host pattern covers observed blob hosts. Direct caller access remains refused. The narrowest sufficient pattern is unestablished.
**Can:** The proposed `Option<Url>` handling fails to distinguish unrelated requests from rejected redirects. Require explicit rejection with 502.
**Did:** Specify SAS-safe handling for parsing, transport errors, tracing and response records. The SAS itself is a bearer credential."

"Class search found blob hosts numbered 1, 3, 7, 11, 12, 13, 30 and 31, plus an unidentified job-log redirect, `results-receiver.actions.githubusercontent.com`, codeload archives, run-log zips and artifact zips."

## May: the narrowest sufficient pattern is an exact list

- `productionresultssa<digits>.blob.core.windows.net` is replaced by an exact set of hosts, the ones Codex's class search observed:
  - productionresultssa1.blob.core.windows.net
  - productionresultssa3.blob.core.windows.net
  - productionresultssa7.blob.core.windows.net
  - productionresultssa11.blob.core.windows.net
  - productionresultssa12.blob.core.windows.net
  - productionresultssa13.blob.core.windows.net
  - productionresultssa30.blob.core.windows.net
  - productionresultssa31.blob.core.windows.net
- They are one constant array in forward.rs, compared case-insensitively with the whole host, with no suffix or pattern match.
- A host outside the list (a new storage account, or any other host) is rejected with the 502 below, which names the host only. Adding a host is a new, one-line sign.
- This fails closed: GitHub moving a log to an unlisted account gives a clear 502, never a wider follow.
- `results-receiver.actions.githubusercontent.com` is not in the set. It is the Actions results service, a different party from Azure blob storage, and nothing yet shows it serving a job log's 302.
  - If a job-log 302 to it is ever observed, it gets its own brief and sign, so it is never folded in here.
  - Until then, a 302 to it gets the same 502.
- Unchanged: the request side. Only GET to Host api.github.com, on exactly `/repos/{owner}/{repo}/actions/jobs/{digits}/logs` with no query. A caller can never address a blob host (still 421).

## Can: three outcomes, never `Option`

`job_log_redirect` returns an enum, so an unrelated request can never be confused with a rejected redirect:
- `Unrelated`: the request is not the one job-log GET, or the answer is not a redirect status. The answer passes back untouched, as today.
- `Follow(Url)`: every check passed. The hub makes the one blob GET.
- `Reject(Why)`: the request is the job-log GET and the answer is a redirect, but some check failed:
  - no Location, two Locations, or a Location that does not parse;
  - not https, userinfo present, or a port other than 443;
  - a host not in the set.

  The caller gets `502 Bad Gateway` with a fixed text naming the reason and, when one parsed, the host only. The 302 is never passed through.

The blob fetch itself answers on the same rule:
- a 200 is relayed with the three headers;
- any other status, a redirect included, is a 502;
- a transport error or timeout is a 502;
- a body past the cap is a 502 when caught before any byte has gone out. After that, the connection is aborted with the error.

## Did: SAS-safe handling, at every place a URL could be kept

The Location's path and query (the SAS) live only in the one `Url` value passed to the one request. No other copy exists.
1. **Parsing:** a parse failure is reported as `Why::Unparseable` with no input text. The `url` crate's error is matched by kind and never formatted with the input. No `{:?}` of the Location, the Url or the header is ever written.
2. **Transport errors:** for the blob request, `chain(&e)` (forward.rs:230) is not used, because hyper's error chain can carry the URI. The 502 says only "the blob host <host> could not be reached" or "… did not answer within <wait>". The error value is dropped unformatted.
3. **Tracing and printing:** the hub has no tracing spans today. The new code adds no log line, `redacted_eprintln!` or span field with the Location or Url. A scan test (test 8) holds forward.rs to that. `seal::redact` does not cover a SAS, so the rule is to never print it, not to redact it.
4. **Response records:**
   - spend.rs already logs the path without its query, and the path logged is the caller's `/repos/…/jobs/ID/logs`, never the blob's. The blob GET is not a GitHub call and spends nothing: no spend line, and no rate-limit header is read from it.
   - cache.rs keeps only a 200 that carries an ETag or Last-Modified. The relayed answer carries only Content-Type, Content-Length and Content-Encoding, so it is never cached. The 302 is never cached, being not a 200.
   - pace.rs is unchanged: the blob GET carries no token identity.
5. **Response to the caller:** the Location header and every other blob header are dropped. Only the three named headers are sent.
6. **Memory:** the Url is a local of the follow future, dropped with it. It is never put into a struct that outlives the request.

## Tests added to the eight of the design

9. `Unrelated` and `Reject` are told apart: a 302 on `/repos/o/r/actions/runs/7/logs` is passed back as 302, and the same 302 with an unlisted host on `/repos/o/r/actions/jobs/7/logs` is a 502. Each is asserted on the status.
10. Every host in the set is followed, and `productionresultssa2`, `productionresultssa310` and `results-receiver.actions.githubusercontent.com` are each rejected with 502.
11. SAS absence on every exit, with a Location whose query holds a marker string. The marker appears in no response body, header, spend line or hub stderr in each case:
    - the blob closes the connection (transport error);
    - the blob stalls past the timeout;
    - the blob answers 500, 302 and an oversized body.
12. An unparseable Location (`https://[`) gives a 502 whose body contains none of the Location's text.

## Rule 7 for this design

1. Class search: the redirecting downloads Codex listed are each covered here or left out on purpose:
   - blob hosts 1, 3, 7, 11, 12, 13, 30 and 31: in the set;
   - results-receiver.actions.githubusercontent.com: out, gets a 502;
   - codeload archives, run-log zips and artifact zips: out, as in the design's "Not in it", each a separate sign.
   My own search of crates/cake-gh/src/hub found the places a URL could be kept: forward.rs's `chain` at :230 and its `refuse` texts, spend.rs, cache.rs and pace.rs. Each is covered under Did. This search is a grep and provisional.
2. Root-run lines: none.
3. Refused classes it touches: the e9a1227 REFUSE, answered above. It is still a widening, and still for Bobby's sign alone after a PASS.
4. Earlier refusals: e9a1227, quoted above. This addendum's head gets one fresh review.

List every instance of the refused class you can find, not only the first.
