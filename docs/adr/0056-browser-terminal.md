# ADR 0056: The terminal in the browser

- Status: Proposed
- Date: 2026-12-28
- Deciders: owner approved the recommended options of M4 in advance

## Context

The panel needs a terminal inside a container ([ADR 0050](0050-server-management-operations.md)). The WebSocket exists; the browser needs something that understands what a shell and full screen programs print.

## Decision

- Use `@xterm/xterm` 6.0.0 with `@xterm/addon-fit` 0.11.0, both MIT, without further dependencies. It is loaded only by the terminal page. Writing an emulator was the alternative, and a partial one breaks on editors and pagers.
- The content security policy is not loosened. xterm creates three `<style>` elements, which `style-src 'self'` refuses, so while it opens it is given stand-ins that write into constructed style sheets (`web/src/lib/terminal/styles.ts`).
- A browser cannot read why a WebSocket upgrade was refused, so the panel asks for the password before it opens one.

## Consequences

- True colour text and some decorations are set by xterm through a `style` attribute, which the policy refuses. They print in the default colour.
- An update of xterm has to be checked against the stand-ins.
- The terminal has not been run in a browser yet; the check belongs to the end of the phase.
