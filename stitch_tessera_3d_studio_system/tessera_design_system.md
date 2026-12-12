---
name: "TESSERA Studio System"
description: "Warm tactile graphite dark-mode UI system for collaborative 3D production and spatial review, inspired by industrial CAD and audio hardware tools."
---

## Overview

TESSERA is a collaborative 3D production and spatial review studio designed for automotive, industrial, and spatial engineering teams. Its visual language rejects generic dark-blue SaaS templates in favor of a warm tactile graphite studio with ultra-clean architectural restraint.

- **Aesthetic:** Edge-to-edge flush panes separated by 1px hairline dividers, flat hover fills, crisp 4px corners, and zero drop shadows outside floating viewport HUDs.
- **Hierarchy:** Achieved through subtle tonal steps across warm charcoal and graphite surfaces, disciplined typographic scale, and strict tabular numeric telemetry.
- **Restraint:** One signature accent—Industrial Signal Vermilion (`#F2542D`)—reserved exclusively for primary release actions, active gizmo handles, and active tab underlines. Semantic status indicators appear only as 6px circles, never loud colored pills.

## Colors

The palette is anchored in warm charcoal and graphite neutrals paired with Bone Ink (`#EDEDEC`) for primary legibility and Signal Vermilion (`#F2542D`) for high-priority studio actions.

```yaml
colors:
  canvas: "#111113"
  surface: "#161619"
  surface-elevated: "#1A1A1E"
  surface-hover: "#1E1E22"
  hairline: "#242429"
  hairline-elevated: "#2C2C32"
  graphite-600: "#2A2A30"
  ink: "#EDEDEC"
  ink-secondary: "#9898A0"
  ink-muted: "#5C5C64"
  accent: "#F2542D"
  on-accent: "#111113"
  sage: "#34D399"
  ochre: "#FBBF24"
  crimson: "#F87171"
```

## Typography

Headings and interface labels use **Inter** (standing in for Geist Sans) with tight `-0.02em` tracking for architectural precision. Numeric telemetry, frame counts, VRAM budgets, checksums, and coordinates use **JetBrains Mono** (standing in for Geist Mono) with `tabular-nums` so live updates never cause horizontal jitter.

```yaml
typography:
  display-md:
    fontFamily: "Inter"
    fontSize: 28px
    fontWeight: 600
    lineHeight: 34px
    letterSpacing: -0.56px
  headline-lg:
    fontFamily: "Inter"
    fontSize: 20px
    fontWeight: 600
    lineHeight: 26px
    letterSpacing: -0.4px
  headline-md:
    fontFamily: "Inter"
    fontSize: 15px
    fontWeight: 600
    lineHeight: 20px
    letterSpacing: -0.3px
  title-sm:
    fontFamily: "Inter"
    fontSize: 13px
    fontWeight: 500
    lineHeight: 18px
    letterSpacing: -0.13px
  body-md:
    fontFamily: "Inter"
    fontSize: 13px
    fontWeight: 400
    lineHeight: 19px
    letterSpacing: 0px
  body-sm:
    fontFamily: "Inter"
    fontSize: 12px
    fontWeight: 400
    lineHeight: 17px
    letterSpacing: 0px
  label-md:
    fontFamily: "Inter"
    fontSize: 12px
    fontWeight: 500
    lineHeight: 16px
    letterSpacing: 0px
  label-sm:
    fontFamily: "Inter"
    fontSize: 11px
    fontWeight: 500
    lineHeight: 14px
    letterSpacing: 0.22px
  mono-md:
    fontFamily: "JetBrains Mono"
    fontSize: 12px
    fontWeight: 500
    lineHeight: 16px
    letterSpacing: 0px
    fontFeature: "tnum"
  mono-sm:
    fontFamily: "JetBrains Mono"
    fontSize: 11px
    fontWeight: 400
    lineHeight: 15px
    letterSpacing: 0px
    fontFeature: "tnum"
```

## Layout & Spacing

TESSERA uses a flush, edge-to-edge architectural pane grid on desktop (`42px` topbar, `248px` left outliner, fluid 3D viewport, `320px` right inspector) separated by `1px` hairline dividers. On tablet (`1024x768`), the viewport expands edge-to-edge with a floating translucent `300px` inspector drawer and touch-spaced bottom studio dock. On mobile (`390x844`), a `44px` header sits above an unobstructed 56% 3D viewport and a 44% tactile bottom sheet.

```yaml
spacing:
  xs: 4px
  sm: 8px
  md: 12px
  lg: 16px
  xl: 24px
  2xl: 32px
  topbar: 42px
  header-mobile: 44px
```

## Elevation & Depth

Docked panes and toolbars sit completely flat on `#161619` separated by `1px solid #242429` hairlines—never nested cards or drop shadows. Depth is reserved strictly for floating 3D viewport HUDs (`#1A1A1E` at 85% opacity with backdrop blur and `1px solid #2C2C32` hairline) and spatial pin anchors over the 3D mesh.

## Shapes

Corner radii are crisp and mechanical: `4px` for buttons, active tree rows, and inline tags; `6px` for floating viewport HUD toolbars and reference thumbnails; `12px` for mobile bottom sheet top corners; and `9999px` for collaborator avatars, spatial pin markers, and 6px semantic status dots.

```yaml
rounded:
  none: 0px
  sm: 4px
  DEFAULT: 4px
  md: 6px
  lg: 12px
  full: 9999px
```

## Motion & Micro-interaction

Interactions feel immediate and damped like precision hardware switches. Hover fills and tab indicator transitions resolve within 100ms, while floating drawers and bottom sheets decelerate smoothly over 200ms. No decorative pulsing or ambient loops.

```yaml
motion:
  state-change:
    duration: 100ms
    delay: 0ms
    timingFunction: ease-out
  drawer-enter:
    duration: 200ms
    delay: 0ms
    timingFunction: cubic-bezier(0.2, 0, 0, 1)
  drawer-exit:
    duration: 150ms
    delay: 0ms
    timingFunction: cubic-bezier(0.3, 0, 1, 1)
```

## Voice & Content Strategy

Copy is technical, terse, and unambiguous. Use sentence case for notes and descriptions, concise title case for panel tabs and action verbs (`Release Gate 5/6`, `Drop Pin`, `Focus Camera`, `Resolve`), and strict `tabular-nums` formatting for all telemetry (`118,400 / 150,000`, `94.2 / 128 MB`, `#1,428`). Never use marketing fluff or decorative filler.

## Components

Component implementations live as individual HTML sticker sheet files in
`components/`. Each file contains the canonical, styled HTML components with
`<!-- COMPONENT: name -->` comment markers. Read each file before use.

- **Badge** → `@components/badge.html` — `badge-numeric`, `badge-dot`
- **Button** → `@components/button.html` — `button-primary`, `button-icon`, `button-with-icon`
- **List** → `@components/list.html` — `list-single`, `list-two-line`, `list-leading-icon`, `list-trailing-action`, `list-interactive`, `list-interactive-2`
- **Tabs** → `@components/tabs.html` — `tabs-horizontal`, `tabs-with-icon`
- **Typography** → `@components/typography.html` — `typography-display`, `typography-body`, `typography-label`
