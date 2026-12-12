# cake's recipes. `just --list` names them. A recipe that needs a program this machine does not
# have on PATH can be run as `nix shell nixpkgs#<program> -c just <recipe>`.

# design/tokens.css from design/tokens.json (commit the result)
tokens:
    bun design/gen-tokens.ts

# the drift gate: the committed design/tokens.css is exactly what design/tokens.json renders
tokens-check:
    bun design/gen-tokens.ts --check
    bun design/gen-assets.ts --check
    bun test design/gen-tokens.test.ts

# the components as fragments, by cake's own renderer: design/parts/ (cake = a built cake binary)
design-parts cake="cake":
    {{cake}} ui parts --out design/parts

# design/SUMMARY.md from the tokens and the parts (commit the result)
summary cake="cake": (design-parts cake)
    bun design/gen-summary.ts

# its drift gate
summary-check cake="cake": (design-parts cake)
    bun test design/gen-summary.test.ts

# the accessibility gate: axe over every part, docs story and screen; needs a Chrome (CHROME=path names one)
a11y cake="cake": (design-parts cake)
    bun test design/a11y.test.ts
    npm ci --ignore-scripts --prefix design/storybook
    bun design/a11y.ts

# the design system as a static site at design/storybook-static/, from a built cake binary
design cake="cake": tokens-check (design-parts cake)
    cd design/storybook && npm ci && npm run build
