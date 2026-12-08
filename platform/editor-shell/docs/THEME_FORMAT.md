# Broadsword Shell Theme Format v1

## Overview

A theme file defines shell colors (`#rrggbbaa`) and integer metrics using LF-only UTF-8 text (`schema=1`) with keys in a fixed canonical order.

## Canonical Key Order

```text
schema=1
name=<theme_name>
bg=#rrggbbaa
panel_bg=#rrggbbaa
header_bg=#rrggbbaa
header_active_bg=#rrggbbaa
border=#rrggbbaa
text=#rrggbbaa
text_muted=#rrggbbaa
accent=#rrggbbaa
error_bg=#rrggbbaa
dormant_bg=#rrggbbaa
header_height=<int>
border_width=<int>
tab_padding=<int>
font_cell_w=<int>
font_cell_h=<int>
```

## Rules

- Theme changes affect painting only and never alter layout files or dock trees.
- Every color must start with `#` followed by 8 hex digits (`rrggbbaa`).
- Every size metric must be a positive integer.
