# cake hub: follow GitHub's job-log redirect, one path, one host family, read-only

Design and brief only. Nothing is built or shipped before Bobby's sign. It is a widening: the hub would make requests to a host outside its allowlist. Queue: after the cake#439 stack (bdelanghe/cake#445, #446, #447).

## The gap, verbatim (from Home CI, via the Consolidator)

"cake hub: Host "productionresultssa31.blob.core.windows.net" is not one the hub forwards to; it sends api.github.com and uploads.github.com only" / "gh: HTTP 421"

What happens today, from reading crates/cake-gh/src/hub/forward.rs (`Forward::target` at :200, `call` at :334):
1. `gh api repos/O/R/actions/jobs/ID/logs` reaches the hub over its socket with Host api.github.com.
2. The hub forwards it under its token. GitHub answers 302 with a Location like `https://productionresultssa31.blob.core.windows.net/...?<SAS query>`. The hub's hyper client follows no redirects, so the 302 goes back to gh.
3. gh follows the redirect through the same socket with Host productionresultssa31.blob.core.windows.net, and `target` refuses it with 421.

## The fix: the hub follows that one redirect itself; the Host allowlist is unchanged

Callers still cannot send anything to any blob host: a request with a blob Host keeps getting 421, so the hub never becomes a proxy to Azure. Only the hub, and only on GitHub's own 302 to one named request, fetches one URL.

When all of these hold, the hub follows the redirect itself:
- **Request:** GET, Host api.github.com, a path exactly `/repos/{owner}/{repo}/actions/jobs/{digits}/logs` with no query. Nothing else: not run logs (`actions/runs/*/logs`, a zip), not artifacts, no other method.
- **Answer:** GitHub answered 302 (or 301, 303, 307 or 308) with one Location header.
- **Location:** parsed as a URL with scheme https, no userinfo, no port or port 443, and a host matching exactly `productionresultssa<digits>.blob.core.windows.net`. That is GitHub's results-storage account family, not `*.blob.core.windows.net`, because anyone can create an account under that suffix. The pattern is one constant, and tests can swap in a local fake.

The hub then sends one GET to that Location:
- with no Authorization header, so the hub's token and an App installation token never go to Azure (the SAS in the query is the credential GitHub chose);
- with no caller header except Accept; User-Agent is `cake-hub`;
- followed by no further redirect;
- under the same quiet-time timeout;
- with a body cap (proposed 64 MiB; a larger log is cut with an error, never silently).

What goes back to the caller:
- On a 200 from the blob: a 200 with only Content-Type, Content-Length and Content-Encoding from the blob, and the body streamed.
- On any other answer, or on a Location that fails the checks: a 502 saying "cake hub: GitHub's job-log redirect went to <host only>, which the hub does not follow". The 302 itself is never passed through for this path, so gh never sees a blob Location.
- Anything the hub records names the job id and the blob host only, never the Location's path or query (the SAS is a bearer credential). `seal::redact` does not cover a SAS query, so the hub must not keep the URL at all.

Every other request and answer is unchanged. A 302 on any other path still goes back to the caller as it does today.

## Where it goes in the code

- One function in crates/cake-gh/src/hub/forward.rs, `job_log_redirect(method, path, status, location) -> Option<Url>`. It is pure, and every check above lives there.
- In `call`, after the upstream head arrives: if `job_log_redirect` returns Some, issue the second GET on the same client and answer from it. There is no other new path.
- The docs: the module comment at forward.rs:1-16 and the `target` doc gain one paragraph.

## Tests (each must fail before the change, or prove a refusal holds)

1. A fake GitHub answers 302 to a fake blob for `/repos/o/r/actions/jobs/7/logs`. The caller gets 200 and the blob's body, and the fake blob saw no Authorization header and no caller header but Accept.
2. The same 302 on `/repos/o/r/actions/runs/7/logs` and on `/repos/o/r/actions/jobs/7/logs?x=1` is passed back untouched, and not followed.
3. These Locations each give a 502 and no request to them: http scheme, userinfo, port 8443, `evil.blob.core.windows.net`, `productionresultssa31.blob.core.windows.net.evil.example`, and two Location headers.
4. A caller request with Host productionresultssa31.blob.core.windows.net is still 421: the allowlist is unchanged.
5. A blob answer of 302 is not followed: 502.
6. The body cap cuts with an error.
7. The SAS query appears nowhere in the hub's output, its records or the 502 text.
8. The guard: a scan test that the blob host pattern appears in forward.rs only, in the one constant.

## What the sign covers

The cake hub may, for GET /repos/*/actions/jobs/*/logs only, follow GitHub's redirect to https://productionresultssa<N>.blob.core.windows.net. It does so with no token and read-only, and returns the log to the caller. No caller can address that host.

## Not in it

Run-level log zips, artifacts and any other blob path. Codeload (codeload.github.com, the archive downloads) is a separate host and a separate sign. It would follow this same shape and should be briefed on its own if it is wanted.

List every instance of the refused class you can find, not only the first. Today one is known: the 421 above. GitHub's other redirecting downloads (run log zips, artifact zips, codeload archives) fail the same way through the hub, and each is left out of this sign on purpose (see Not in it). No search for further instances was run.
