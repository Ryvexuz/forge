# Vector2D SVG Subset (`docs/SVG_SUBSET.md`)

`vector2d::svg::parse_svg` implements a strict SVG 1.1 subset. Any element or attribute outside this list fails closed with `SvgError::Unsupported(<name>)`.

## Supported Elements

- Structure & definitions: `svg`, `g`, `defs`, `clipPath`
- Shapes: `path`, `rect` (`rx`, `ry`), `circle`, `ellipse`, `line`, `polyline`, `polygon`
- Gradients: `linearGradient`, `radialGradient`, `stop`

## Supported Attributes

- Canvas/view: `width`, `height`, `viewBox`, `id`
- Transforms: `transform` (`matrix`, `translate`, `scale`, `rotate`, `skewX`, `skewY`)
- Painting & opacity: `fill`, `stroke`, `stroke-width`, `stroke-linecap`, `stroke-linejoin`, `stroke-miterlimit`, `fill-rule`, `opacity`, `fill-opacity`, `stroke-opacity`
- Clipping: `clip-path` (`url(#id)`)
- Gradients: `x1`, `y1`, `x2`, `y2`, `cx`, `cy`, `r`, `fx`, `fy`, `offset`, `stop-color`, `stop-opacity`, `gradientUnits`, `gradientTransform`, `spreadMethod`
- Path data `d`: `M/m`, `L/l`, `H/h`, `V/v`, `C/c`, `S/s`, `Q/q`, `T/t`, `A/a`, `Z/z`

## Explicitly Excluded (Return `SvgError::Unsupported`)

- `text` / `tspan` (handled by Node `1.4` `text`)
- `filter`, `mask`, `pattern`, `image`, `use`, `style` (CSS stylesheets)
- `stroke-dasharray`, `stroke-dashoffset` (dashed stroking not in Tier 1 subset)
