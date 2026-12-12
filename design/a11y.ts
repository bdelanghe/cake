// design/a11y.ts: the accessibility gate. axe-core, every rule it has on by default, over every part
// `cake ui parts` writes, every docs story and every screen, in the light theme and the dark, in a real browser.
// Any violation fails it. Nothing is hosted: it writes one page (axe, the stylesheet and every
// fragment inside it) and reads the result back from a headless Chrome on this machine.
//
//   bun design/a11y.ts            check, with the Chrome in $CHROME or on PATH as google-chrome
//   bun design/a11y.ts --page F   only write the page to F: open it in any browser to read the result
//
// Needs `cake ui parts --out design/parts` and `npm ci` in design/storybook (for axe-core) first;
// without either it fails. No result from the browser is a failure too, never a pass.
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { guideHtml, inList } from "./storybook/scripts/guide.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const PARTS = join(here, "parts");
const AXE = process.env.AXE ?? join(here, "storybook/node_modules/axe-core/axe.min.js");
const ASSETS = join(here, "../assets");
const TYPES: Record<string, string> = { svg: "image/svg+xml", png: "image/png" };

// the stories written by hand: the docs, and the screens made of the parts
const HAND_WRITTEN = ["docs", "screens"];

// A screen takes a fragment the way the Storybook build does, `import html from "….html?raw"`
// (Vite's suffix: the file's text). Bun has no such suffix, so here it means the same thing.
Bun.plugin({
  name: "raw",
  setup(build) {
    build.onResolve({ filter: /\.html\?raw$/ }, (a) => ({ path: join(dirname(a.importer), a.path.slice(0, -"?raw".length)) }));
    build.onLoad({ filter: /\.html$/ }, (a) => ({ contents: `export default ${JSON.stringify(readFileSync(a.path, "utf8"))};`, loader: "js" }));
  },
});

type Story = { id: string; html: string };
export type Finding = { story: string; theme: string; rule: string; impact: string; help: string; target: string };
export type Result = { checked: number; stories: number; passes: number; incomplete: Finding[]; violations: Finding[] };

/** Every fragment, every docs story and every screen, as the html Storybook shows. */
export async function stories(): Promise<Story[]> {
  const index: { name: string; state: string; file: string }[] = JSON.parse(readFileSync(join(PARTS, "parts.json"), "utf8"));
  const found = index.map((p) => ({ id: `${p.name}.${p.state}`, html: inList(p.name, readFileSync(join(PARTS, p.file), "utf8")) }));
  for (const g of JSON.parse(readFileSync(join(PARTS, "guide.json"), "utf8"))) found.push({ id: `${g.name}.guide`, html: guideHtml(g) });
  for (const dir of HAND_WRITTEN.map((d) => join(here, "storybook/stories", d)).filter((d) => existsSync(d))) {
    for (const file of [...new Bun.Glob("*.stories.js").scanSync(dir)].sort()) {
      const { default: meta, ...shown } = await import(join(dir, file));
      for (const [name, story] of Object.entries(shown) as [string, { render: () => string }][]) {
        found.push({ id: `${meta.title}/${name}`, html: story.render() });
      }
    }
  }
  return found.map((s) => ({ ...s, html: inlineAssets(s.html) }));
}

/** An image's address becomes the image, so the page stands alone. */
function inlineAssets(html: string): string {
  return html.replace(/"\.?\/assets\/([\w.-]+)"/g, (_, file: string) => {
    const type = TYPES[file.split(".").pop() ?? ""];
    if (!type) throw new Error(`${file}: no image type for this name`);
    return `"data:${type};base64,${readFileSync(join(ASSETS, file)).toString("base64")}"`;
  });
}

// Runs in the page. Each story is put in <main>, alone, and axe reads <main>: a fragment is a piece
// of a page, so the rules about a whole document (one h1, one main) are not asked of it.
async function inPage() {
  const g = globalThis as any;
  const doc = g.document;
  const { stories } = JSON.parse(doc.getElementById("stories").textContent);
  const out: any = { checked: 0, stories: stories.length, passes: 0, incomplete: [], violations: [] };
  const main = doc.querySelector("main");
  try {
    for (const theme of ["light", "dark"]) {
      doc.documentElement.setAttribute("data-theme", theme);
      for (const s of stories) {
        main.innerHTML = s.html;
        await Promise.all([...doc.images].map((i: any) => i.decode()));
        const r = await g.axe.run(main);
        out.checked += 1;
        out.passes += r.passes.length;
        for (const kind of ["violations", "incomplete"]) {
          for (const v of r[kind]) {
            for (const node of v.nodes) {
              out[kind].push({ story: s.id, theme, rule: v.id, impact: v.impact, help: v.help, target: node.target.join(" ") });
            }
          }
        }
      }
    }
  } catch (e) {
    out.error = String(e);
  }
  main.textContent = "";
  doc.getElementById("result").textContent = JSON.stringify(out);
}

const inScript = (s: string) => s.replace(/<\/script/gi, "<\\/script").replace(/<!--/g, "<\\!--");

export function page(list: Story[], axe: string): string {
  const css = readFileSync(join(PARTS, "ui.css"), "utf8") + readFileSync(join(here, "storybook/.storybook/story-chrome.css"), "utf8");
  const data = JSON.stringify({ stories: list }).replace(/</g, "\\u003c");
  return (
    '<!doctype html><html lang="en"><head><meta charset="utf-8"><title>cake: accessibility check</title>' +
    '<meta name="viewport" content="width=device-width,initial-scale=1">' +
    // a colour caught half way through a fade is not a colour the page has
    `<style>${css}*,*::before,*::after{animation:none!important;transition:none!important}</style></head><body><main></main>` +
    `<pre id="result"></pre><script type="application/json" id="stories">${data}</script>` +
    `<script>${inScript(axe)}</script><script>(${inScript(inPage.toString())})()</script></body></html>`
  );
}

/** The result in the page a browser read back. Throws when there is none. */
export function readResult(dom: string): Result {
  const text = dom.match(/<pre id="result">([^]*?)<\/pre>/)?.[1];
  if (!text) throw new Error("the browser gave no result");
  const r = JSON.parse(text.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&"));
  if (r.error) throw new Error(`axe stopped: ${r.error}`);
  if (!r.stories || r.checked !== r.stories * 2) throw new Error(`axe checked ${r.checked} of ${r.stories * 2}`);
  return r;
}

async function main(args: string[]) {
  for (const [path, how] of [[join(PARTS, "parts.json"), "cake ui parts --out design/parts"], [AXE, "npm ci in design/storybook"]]) {
    if (!existsSync(path)) throw new Error(`${path} is not there: run ${how} first`);
  }
  const html = page(await stories(), readFileSync(AXE, "utf8"));
  const at = args.indexOf("--page");
  if (at >= 0) {
    writeFileSync(args[at + 1], html);
    console.log(`wrote ${args[at + 1]}`);
    return;
  }
  const chrome = process.env.CHROME ?? Bun.which("google-chrome") ?? Bun.which("chromium");
  if (!chrome) throw new Error("no Chrome: set CHROME to one");
  const dir = mkdtempSync(join(tmpdir(), "cake-a11y-"));
  try {
    const file = join(dir, "page.html");
    writeFileSync(file, html);
    // headless Chrome now and then exits without the page's result (seen on CI 12-10, #246, on a change that
    // touched no design file): it is asked again, up to three times, and what it said is shown when it never answers
    let r: Result | undefined;
    for (let attempt = 1; !r; attempt++) {
      const run = Bun.spawnSync(
        [chrome, "--headless", "--disable-gpu", "--no-first-run", `--user-data-dir=${join(dir, `profile-${attempt}`)}`, "--window-size=1280,900", "--virtual-time-budget=600000", "--dump-dom", pathToFileURL(file).href],
        { stderr: "pipe", timeout: 300_000, maxBuffer: 64 * 1024 * 1024 },
      );
      try {
        r = readResult(run.stdout.toString());
      } catch (e) {
        const said = run.stderr.toString().trim().split("\n").slice(-20).join("\n");
        console.error(`try ${attempt}: Chrome exited ${run.exitCode ?? `by ${run.signalCode}`} with no result${said ? `; its last words:\n${said}` : ""}`);
        if (attempt >= 3) throw e;
      }
    }
    const line = (f: Finding) => `  ${f.story} (${f.theme}): ${f.rule}, ${f.impact}: ${f.help}: ${f.target}`;
    // what axe could not decide is said, and is not a failure: it is neither a pass nor a fault
    console.log(`${r.checked} checks of ${r.stories} stories: ${r.violations.length} violations, ${r.incomplete.length} axe could not decide, ${r.passes} passes`);
    for (const f of r.incomplete) console.log(`could not decide\n${line(f)}`);
    for (const f of r.violations) console.error(`violation\n${line(f)}`);
    if (r.violations.length) process.exitCode = 1;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

if (import.meta.main) await main(process.argv.slice(2));
