# The public shop, cake.place

`https://cake.place/` is meant to show the REAL cake shop, for `bdelanghe/cake` only: its cakes, slices, pull requests and states. No other repo or owner ever appears. Nothing is deployed yet.

- `build-live.sh CAKE OUT`: reads `bdelanghe/cake` with a read-only `GH_TOKEN` (in CI, the workflow's own `GITHUB_TOKEN`: `contents: read`, `pull-requests: read`), writes the shop snapshot with `cake shop --repo bdelanghe/cake` (that reads one repo; it never lists the owner's other repos and never asks `/user`), checks the snapshot is exactly one public repo, runs `cake serve ui --public` on loopback and saves every page and asset into OUT. Links go to `github.com/bdelanghe/cake`, never a tailnet host.
- `build.sh CAKE OUT`: the demo. A made-up bakery, `cake serve ui --demo` (no links at all to a diff), no GitHub. For tests and Storybook and the shape of the site.
- `crawl.sh`: the crawl both use. A static host ignores a query string, so `/t/0?page=2` is saved as `/t/0/page-2` and `/?baker=x` as `/`.
- `gate.sh`: the privacy gate, a scan of what ships. Demo mode: no tailnet address, private owner or tool, machine path, name or email. `--live DIR`: no tailnet address, no email, no machine path, no repo but `bdelanghe/cake`, no owner but bdelanghe, and no link to a host but github.com (cake.place and the SVG namespace too). A match fails the build. `--self-test` proves both modes.
- `wrangler.jsonc`: Cloudflare Workers static assets for `cake.place`, serving `out/`.
- `.github/workflows/site.yml`: on GitHub-hosted runners (the repo is public, so free), builds the demo and the live shop, runs both gates, uploads the live site as an artifact. Woken by events, never a timer: a push to main (every landing), a finished `check` run (a PR's CI moved; run from main, on main's code), and a pull request touching the site. It deploys nothing.

## Not done yet (needs Bobby, or a token an agent mints later)

- the deploy job (`wrangler deploy` from `site/`, on a push to main and a finished `check` run only, never on a pull request);
- the Cloudflare API token as a GitHub secret. Scoped to this one site: Account, Workers Scripts, Edit; Zone (cake.place only), Workers Routes, Edit and DNS, Edit. Plus the account id as `CLOUDFLARE_ACCOUNT_ID`. Check the exact names in Cloudflare's token screen when it is minted;
- the DNS for `www`, DNSSEC and the anti-spoofing records;
- the landing page, `/design/` and `/docs/`;
- Sign in with GitHub (below).

## Sign in with GitHub (planned, not built, no app created)

The site stays static. One small Worker route handles the login: `/auth/login` sends the visitor to GitHub, `/auth/callback` swaps the code for the visitor's public identity and sets a session cookie (HttpOnly, Secure, SameSite=Lax, signed). Nothing else is dynamic.

- Scope: none. An OAuth app with no scope reads the public profile only (login, name, avatar). No repo scope, no email. Ask for more only when a feature needs it, and then say why.
- What signing in unlocks, to start: a greeting by name, and a shelf of cakes for the visitor's own PUBLIC repos (public repo list only, the same read the shop already does, with the visitor's own token for one request, never stored). Never private repos, never any bakehouse that is not public.
- The privacy gate stays. The signed-in view is built at request time from public data only and goes through the same rule: nothing that is not public.

What Bobby (or an agent for the secret) has to do, nothing done yet:

1. Create a GitHub OAuth App (not a GitHub App): name `cake place`, homepage `https://cake.place`, callback `https://cake.place/auth/callback`, no scopes requested in code.
2. The client id goes in `wrangler.jsonc` as a plain var. The client secret goes in as a Worker secret (`wrangler secret put GITHUB_CLIENT_SECRET`), minted and put there by an agent, never pasted in chat or committed. A second random secret signs the session cookie, the same way.
