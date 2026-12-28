//! What nodes there are. Each is a line of WGSL with its inputs in `{ }`.

use crate::def::Node;

/// The word of the node that everything is for.
pub const OUTPUT: &str = "output";

/// How many numbers a value has. One number fits everywhere, and takes the place of all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Width {
    /// As many as the widest of the inputs that say this.
    Any,
    One,
    Two,
    Three,
    Four,
}

/// What an input is without a wire.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Usual {
    /// Numbers that somebody can change on the node.
    Numbers(&'static [f32]),
    /// Something of the surface, by its name in the shader, and what people call it.
    Surface(&'static str, &'static str),
    /// It has to have a wire or a number to count at all.
    Nothing,
}

#[derive(Clone, Copy, Debug)]
pub struct Input {
    pub name: &'static str,
    pub title: &'static str,
    pub width: Width,
    pub usual: Usual,
    /// Where an editor lets one drag it.
    pub range: Option<[f32; 2]>,
    /// The numbers are a colour.
    pub color: bool,
}

/// An output: part of what the line gives.
#[derive(Clone, Copy, Debug)]
pub struct Port {
    /// The first one of a node also goes without its name.
    pub name: &'static str,
    pub title: &'static str,
    pub width: Width,
    /// Which part it is, such as `.x`.
    pub part: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Choice {
    /// Each word with what stands for it in the line.
    Words(&'static [(&'static str, &'static str)]),
    /// The name of a parameter.
    Parameter,
    /// The name of a parameter that is a picture, or the path of a file.
    Picture,
    /// Lines of WGSL.
    Code,
    /// Names, each with how many numbers it has.
    Names,
}

/// A field of a node that is not a number.
#[derive(Clone, Copy, Debug)]
pub struct Opt {
    pub name: &'static str,
    pub title: &'static str,
    pub usual: &'static str,
    pub choice: Choice,
}

#[derive(Clone, Copy, Debug)]
pub struct Kind {
    /// Its name in files.
    pub word: &'static str,
    pub title: &'static str,
    pub group: &'static str,
    pub about: &'static str,
    /// Others call it this.
    pub also: &'static str,
    pub inputs: &'static [Input],
    pub options: &'static [Opt],
    pub outputs: &'static [Port],
    /// What the whole line gives.
    pub width: Width,
    pub code: &'static str,
    /// Parts of the library that the line uses.
    pub needs: &'static [&'static str],
    /// Whether it can be used to move the points of a model, where there are no pixels yet.
    pub points: bool,
}

/// The groups in the order of the menu.
pub const GROUPS: [&str; 6] = [
    "Values", "Surface", "Pictures", "Patterns", "Math", "Layers",
];

const fn port(name: &'static str, title: &'static str, width: Width, part: &'static str) -> Port {
    Port {
        name,
        title,
        width,
        part,
    }
}

const OUT: &[Port] = &[port("out", "Result", Width::Any, "")];
const COLOR: &[Port] = &[
    port("color", "Color", Width::Three, ".xyz"),
    port("r", "Red", Width::One, ".x"),
    port("g", "Green", Width::One, ".y"),
    port("b", "Blue", Width::One, ".z"),
    port("alpha", "Alpha", Width::One, ".w"),
];
const PLACE: &[Port] = &[
    port("out", "Place", Width::Three, ""),
    port("x", "X", Width::One, ".x"),
    port("y", "Y", Width::One, ".y"),
    port("z", "Z", Width::One, ".z"),
];

const fn input(name: &'static str, title: &'static str, width: Width, usual: Usual) -> Input {
    Input {
        name,
        title,
        width,
        usual,
        range: None,
        color: false,
    }
}

const fn number(name: &'static str, title: &'static str, usual: &'static [f32]) -> Input {
    input(name, title, Width::One, Usual::Numbers(usual))
}

const fn share(name: &'static str, title: &'static str, usual: &'static [f32]) -> Input {
    Input {
        range: Some([0.0, 1.0]),
        ..number(name, title, usual)
    }
}

const fn any(name: &'static str, title: &'static str, usual: &'static [f32]) -> Input {
    input(name, title, Width::Any, Usual::Numbers(usual))
}

const fn color(name: &'static str, title: &'static str, usual: &'static [f32]) -> Input {
    Input {
        color: true,
        ..input(name, title, Width::Three, Usual::Numbers(usual))
    }
}

const UV: Input = input(
    "uv",
    "Coordinates",
    Width::Two,
    Usual::Surface("at.uv", "Of the model"),
);
const WORLD: Input = input(
    "position",
    "Place",
    Width::Three,
    Usual::Surface("at.world", "In the world"),
);
const NORMAL: Input = input(
    "normal",
    "Normal",
    Width::Three,
    Usual::Surface("at.normal", "Of the surface"),
);
const PICTURE: Opt = Opt {
    name: "picture",
    title: "Picture",
    usual: "",
    choice: Choice::Picture,
};

/// For a file that is not a parameter, which would say it itself.
const READ_AS: Opt = words(
    "as",
    "Read As",
    "color",
    &[("color", "color"), ("data", "data")],
);

const REPEATS: Opt = words(
    "repeats",
    "Repeats",
    "yes",
    &[("yes", "picture"), ("no", "graph_untiled")],
);

const fn words(
    name: &'static str,
    title: &'static str,
    usual: &'static str,
    all: &'static [(&'static str, &'static str)],
) -> Opt {
    Opt {
        name,
        title,
        usual,
        choice: Choice::Words(all),
    }
}

const PLAIN: Kind = Kind {
    word: "",
    title: "",
    group: "Math",
    about: "",
    also: "",
    inputs: &[],
    options: &[],
    outputs: OUT,
    width: Width::Any,
    code: "",
    needs: &[],
    points: true,
};

/// Something with one value.
const fn one(
    word: &'static str,
    title: &'static str,
    about: &'static str,
    also: &'static str,
    code: &'static str,
) -> Kind {
    const INPUTS: &[Input] = &[any("x", "Value", &[0.0])];
    Kind {
        word,
        title,
        about,
        also,
        inputs: INPUTS,
        code,
        ..PLAIN
    }
}

/// Something with two.
const fn two(
    word: &'static str,
    title: &'static str,
    about: &'static str,
    also: &'static str,
    inputs: &'static [Input],
    code: &'static str,
) -> Kind {
    Kind {
        word,
        title,
        about,
        also,
        inputs,
        code,
        ..PLAIN
    }
}

const SUM: &[Input] = &[any("a", "A", &[0.0]), any("b", "B", &[0.0])];
const PRODUCT: &[Input] = &[any("a", "A", &[1.0]), any("b", "B", &[1.0])];
const ARROWS: &[Input] = &[
    input("a", "A", Width::Three, Usual::Numbers(&[0.0, 1.0, 0.0])),
    input("b", "B", Width::Three, Usual::Numbers(&[0.0, 1.0, 0.0])),
];

/// What the output takes. The names are those of `Graph` in `graph.wgsl` of the crate `gpu`.
const RESULTS: &[Input] = &[
    color("color", "Color", &[0.8, 0.8, 0.8]),
    share("alpha", "Alpha", &[1.0]),
    share("metallic", "Metallic", &[0.0]),
    share("roughness", "Roughness", &[0.5]),
    input(
        "normal",
        "Normal",
        Width::Three,
        Usual::Surface("at.normal", "Of the surface"),
    ),
    color("glow", "Glow", &[0.0, 0.0, 0.0]),
    share("occlusion", "Open to Light", &[1.0]),
    input("offset", "Offset", Width::Three, Usual::Nothing),
];

/// Every node, in the order of the menu.
pub const KINDS: &[Kind] = &[
    Kind {
        word: OUTPUT,
        title: "Material",
        group: "",
        about: "What light falls on. The offset moves the points of the model, in metres in the world",
        also: "result master",
        inputs: RESULTS,
        outputs: &[],
        ..PLAIN
    },
    // ---- Values ----
    Kind {
        word: "number",
        title: "Number",
        group: "Values",
        about: "One number",
        also: "constant scalar float",
        inputs: &[number("value", "Value", &[0.0])],
        width: Width::One,
        code: "{value}",
        ..PLAIN
    },
    Kind {
        word: "color",
        title: "Color",
        group: "Values",
        about: "A color",
        also: "constant rgb",
        inputs: &[color("value", "Color", &[0.8, 0.8, 0.8])],
        width: Width::Three,
        code: "{value}",
        ..PLAIN
    },
    Kind {
        word: "vector",
        title: "Direction or Place",
        group: "Values",
        about: "Three numbers",
        also: "constant vector3 xyz",
        inputs: &[input(
            "value",
            "X, Y, Z",
            Width::Three,
            Usual::Numbers(&[0.0, 1.0, 0.0]),
        )],
        width: Width::Three,
        code: "{value}",
        ..PLAIN
    },
    Kind {
        word: "parameter",
        title: "Parameter",
        group: "Values",
        about: "What others can change: instances, levels, scripts and cutscenes",
        also: "property variable exposed",
        options: &[Opt {
            name: "name",
            title: "Parameter",
            usual: "",
            choice: Choice::Parameter,
        }],
        outputs: &[
            port("out", "Value", Width::Any, ""),
            port("alpha", "Alpha", Width::One, ".w"),
        ],
        ..PLAIN
    },
    Kind {
        word: "time",
        title: "Time",
        group: "Values",
        about: "Seconds since the game began, and waves between 0 and 1",
        also: "seconds clock animate pulse sine",
        inputs: &[number("speed", "Speed", &[1.0])],
        outputs: &[
            port("out", "Seconds", Width::One, ".x"),
            port("wave", "Wave", Width::One, ".y"),
            port("saw", "Rise", Width::One, ".z"),
        ],
        width: Width::Three,
        code: "graph_clock(at.seconds * {speed})",
        needs: &["clock"],
        ..PLAIN
    },
    // ---- Surface ----
    Kind {
        word: "coordinates",
        title: "Coordinates",
        group: "Surface",
        about: "Where on its pictures a point is: larger or smaller, turned, moved, and moving with time",
        also: "uv texcoord tiling offset rotator panner texture",
        inputs: &[
            input("uv", "Of", Width::Two, Usual::Surface("{set}", "The set")),
            input(
                "scale",
                "How Often",
                Width::Two,
                Usual::Numbers(&[1.0, 1.0]),
            ),
            number("turn", "Turn (degrees)", &[0.0]),
            input("move", "Move", Width::Two, Usual::Numbers(&[0.0, 0.0])),
            input("pan", "Per Second", Width::Two, Usual::Numbers(&[0.0, 0.0])),
        ],
        options: &[words(
            "set",
            "Set",
            "first",
            &[("first", "at.uv"), ("second", "second_uv(at)")],
        )],
        outputs: &[
            port("out", "Coordinates", Width::Two, ""),
            port("u", "U", Width::One, ".x"),
            port("v", "V", Width::One, ".y"),
        ],
        width: Width::Two,
        code: "graph_turned({uv}, {turn}) * {scale} + {move} + fract({pan} * at.seconds)",
        needs: &["turned"],
        ..PLAIN
    },
    Kind {
        word: "position",
        title: "Place",
        group: "Surface",
        about: "Where a point is: in the world, next to the thing it is on, or in its model",
        also: "world object local space",
        options: &[words(
            "in",
            "In",
            "world",
            &[
                ("world", "at.world"),
                ("thing", "(at.world - at.origin)"),
                ("model", "at.local"),
            ],
        )],
        outputs: PLACE,
        width: Width::Three,
        code: "{in}",
        ..PLAIN
    },
    Kind {
        word: "thing",
        title: "Place of the Thing",
        group: "Surface",
        about: "Where the thing itself is. The same for all of its points",
        also: "object origin pivot actor",
        outputs: PLACE,
        width: Width::Three,
        code: "at.origin",
        ..PLAIN
    },
    Kind {
        word: "chance",
        title: "Chance of the Thing",
        group: "Surface",
        about: "Three numbers from 0 to 1 that are others for each thing and stay with it, so that equal things differ",
        also: "per object instance random variation seed id",
        outputs: PLACE,
        width: Width::Three,
        code: "graph_of_thing()",
        needs: &["of_thing"],
        ..PLAIN
    },
    Kind {
        word: "edges",
        title: "Edges and Corners",
        group: "Surface",
        about: "How many metres it is to the next edge of a flat side, to the next corner that dirt gets \
                stuck in, and up from the lowest point of the model",
        also: "curvature wear dirt mask bevel ground height contact",
        outputs: &[
            port("edge", "To an Edge", Width::One, ".x"),
            port("corner", "To a Corner", Width::One, ".y"),
            port("foot", "Above Its Foot", Width::One, ".z"),
        ],
        width: Width::Three,
        code: "edges_at(at)",
        points: false,
        ..PLAIN
    },
    Kind {
        word: "normal",
        title: "Normal",
        group: "Surface",
        about: "The direction that the surface faces, in the world",
        also: "direction pixelnormal vertexnormal",
        outputs: PLACE,
        width: Width::Three,
        code: "at.normal",
        ..PLAIN
    },
    Kind {
        word: "view",
        title: "View",
        group: "Surface",
        about: "The direction to the eye, and how far away it is",
        also: "camera vector depth distance",
        outputs: &[
            port("out", "Direction", Width::Three, ".xyz"),
            port("distance", "Distance", Width::One, ".w"),
        ],
        width: Width::Four,
        code: "vec4<f32>(at.view, at.away)",
        ..PLAIN
    },
    Kind {
        word: "vertex_color",
        title: "Vertex Color",
        group: "Surface",
        about: "What was painted onto the points of the model",
        also: "paint mask",
        outputs: COLOR,
        width: Width::Four,
        code: "at.color",
        ..PLAIN
    },
    Kind {
        word: "side",
        title: "Side",
        group: "Surface",
        about: "1 on the front and 0 on the back",
        also: "two sided backface facing",
        width: Width::One,
        code: "at.front",
        points: false,
        ..PLAIN
    },
    Kind {
        word: "fresnel",
        title: "Edge Light",
        group: "Surface",
        about: "More where the surface turns away from the eye",
        also: "fresnel rim",
        inputs: &[
            NORMAL,
            number("power", "Power", &[5.0]),
            share("least", "At the Middle", &[0.0]),
        ],
        width: Width::One,
        code: "graph_rim({normal}, at.view, {power}, {least})",
        needs: &["rim"],
        ..PLAIN
    },
    Kind {
        word: "own",
        title: "Model's Own Material",
        group: "Surface",
        about: "What the model's file says, to put something over it",
        also: "gltf original base layer",
        outputs: &[
            port("color", "Color", Width::Three, ".color.xyz"),
            port("alpha", "Alpha", Width::One, ".color.w"),
            port("metallic", "Metallic", Width::One, ".metal_rough.x"),
            port("roughness", "Roughness", Width::One, ".metal_rough.y"),
            port("normal", "Normal", Width::Three, ".normal"),
            port("glow", "Glow", Width::Three, ".glow"),
            port("occlusion", "Open to Light", Width::One, ".open"),
        ],
        width: Width::Four,
        code: "own_material(at)",
        points: false,
        ..PLAIN
    },
    // ---- Pictures ----
    Kind {
        word: "picture",
        title: "Picture",
        group: "Pictures",
        about: "What a picture has at some coordinates",
        also: "texture sample image map",
        inputs: &[UV],
        options: &[PICTURE, READ_AS, REPEATS],
        outputs: COLOR,
        width: Width::Four,
        code: "{repeats}{level}_{picture}({uv}{sharp})",
        ..PLAIN
    },
    Kind {
        word: "relief",
        title: "Relief",
        group: "Pictures",
        about: "A normal from a normal map",
        also: "normal map texture bump",
        inputs: &[UV, number("strength", "Strength", &[1.0])],
        options: &[PICTURE, REPEATS],
        width: Width::Three,
        code: "relief(at, {uv}, {repeats}_{picture}({uv}).xyz, {strength})",
        points: false,
        ..PLAIN
    },
    Kind {
        word: "triplanar",
        title: "Picture from Three Sides",
        group: "Pictures",
        about: "A picture that needs no coordinates, because it comes from the directions of the world",
        also: "triplanar world aligned box mapping",
        inputs: &[
            WORLD,
            NORMAL,
            number("scale", "How Often per Metre", &[1.0]),
            number("sharpness", "Sharpness", &[4.0]),
        ],
        options: &[PICTURE, READ_AS, REPEATS],
        outputs: COLOR,
        width: Width::Four,
        code: "graph_three_sides({repeats}{level}_{picture}({position}.zy * {scale}{sharp}), \
               {repeats}{level}_{picture}({position}.xz * {scale}{sharp}), \
               {repeats}{level}_{picture}({position}.xy * {scale}{sharp}), {normal}, {sharpness})",
        needs: &["three_sides"],
        ..PLAIN
    },
    Kind {
        word: "triplanar_relief",
        title: "Relief from Three Sides",
        group: "Pictures",
        about: "A normal from a normal map that needs no coordinates",
        also: "triplanar normal map world aligned",
        inputs: &[
            WORLD,
            NORMAL,
            number("scale", "How Often per Metre", &[1.0]),
            number("sharpness", "Sharpness", &[4.0]),
            number("strength", "Strength", &[1.0]),
        ],
        options: &[PICTURE, REPEATS],
        width: Width::Three,
        code: "graph_relief_of_three({repeats}_{picture}({position}.zy * {scale}).xyz, \
               {repeats}_{picture}({position}.xz * {scale}).xyz, \
               {repeats}_{picture}({position}.xy * {scale}).xyz, {normal}, {sharpness}, {strength})",
        needs: &["three_sides"],
        points: false,
        ..PLAIN
    },
    Kind {
        word: "surface",
        title: "Surface from Pictures",
        group: "Pictures",
        about: "Colour, relief, occlusion, roughness and height at once, from three sides and never the same twice",
        also: "pbr material tiles bricks stochastic hex tiling untiled triplanar",
        inputs: &[
            WORLD,
            NORMAL,
            input(
                "size",
                "Metres of a Picture",
                Width::Two,
                Usual::Numbers(&[2.0, 2.0]),
            ),
            input(
                "cells",
                "Pieces in a Picture",
                Width::Two,
                Usual::Numbers(&[1.0, 1.0]),
            ),
            share("turn", "Turned", &[0.0]),
            number("strength", "Relief", &[1.0]),
            number("scale", "Larger", &[1.0]),
            share("moves", "Goes along with the Thing", &[0.0]),
            number("other", "Other Pieces for Each Number", &[0.0]),
            share("along", "Turns with a Road", &[0.0]),
            Input {
                range: Some([0.0, 0.2]),
                ..number("depth", "Metres Deep", &[0.0])
            },
        ],
        options: &[
            Opt {
                name: "color",
                title: "Color",
                ..PICTURE
            },
            Opt {
                name: "relief",
                title: "Relief",
                ..PICTURE
            },
            Opt {
                name: "data",
                title: "Occlusion, Roughness, Height",
                ..PICTURE
            },
            words(
                "lay",
                "Laid as",
                "loose",
                &[
                    ("loose", "0"),
                    ("bricks", "1"),
                    ("tiles", "2"),
                    ("boards", "3"),
                    ("roof", "4"),
                ],
            ),
        ],
        outputs: &[
            port("color", "Color", Width::Three, ".color"),
            port("normal", "Normal", Width::Three, ".normal"),
            port("roughness", "Roughness", Width::One, ".roughness"),
            port("occlusion", "Open to Light", Width::One, ".occlusion"),
            port("height", "Height", Width::One, ".height"),
            port("piece", "Of the Piece", Width::One, ".piece"),
            port("broad", "Broad Patches", Width::One, ".broad"),
        ],
        width: Width::Three,
        code: "graph_laid_deep_{color}_{relief}_{data}({position}, {normal}, {size} * max({scale}, 0.001), {cells}, {lay}, {turn}, {strength}, {moves}, at.local, {other}, {along}, second_uv(at), at.view, {depth})",
        needs: &["laid"],
        points: false,
    },
    Kind {
        word: "flipbook",
        title: "Flipbook",
        group: "Pictures",
        about: "One after the other of the small pictures that a large one is made of",
        also: "subuv sprite sheet animation atlas",
        inputs: &[
            UV,
            number("columns", "Columns", &[4.0]),
            number("rows", "Rows", &[4.0]),
            input(
                "frame",
                "Which One",
                Width::One,
                Usual::Surface("(at.seconds * 12.0)", "12 a second"),
            ),
        ],
        options: &[PICTURE, READ_AS],
        outputs: COLOR,
        width: Width::Four,
        code: "mix(picture_wide_{picture}(graph_page({uv}, {columns}, {rows}, {frame}), \
               dpdx({uv}) / vec2<f32>({columns}, {rows}), dpdy({uv}) / vec2<f32>({columns}, {rows})), \
               picture_wide_{picture}(graph_page({uv}, {columns}, {rows}, {frame} + 1.0), \
               dpdx({uv}) / vec2<f32>({columns}, {rows}), dpdy({uv}) / vec2<f32>({columns}, {rows})), \
               fract({frame}))",
        needs: &["page"],
        points: false,
    },
    // ---- Patterns ----
    Kind {
        word: "noise",
        title: "Noise",
        group: "Patterns",
        about: "Chance without steps, from 0 to 1: soft, billowing, or in cells",
        also: "perlin value gradient voronoi worley cells random clouds",
        inputs: &[
            WORLD,
            number("scale", "How Often per Metre", &[1.0]),
            Input {
                range: Some([1.0, 6.0]),
                ..number("detail", "Layers", &[1.0])
            },
            share("rough", "Fine Layers", &[0.5]),
        ],
        options: &[words(
            "style",
            "Style",
            "gradient",
            &[
                ("value", "graph_soft"),
                ("gradient", "graph_billow"),
                ("cells", "graph_cells"),
                ("flat gradient", "graph_flat_billow"),
                ("flat cells", "graph_flat_cells"),
            ],
        )],
        outputs: &[
            port("out", "Result", Width::One, ".x"),
            port("cell", "Of the Cell", Width::One, ".y"),
            port("edge", "From the Edge", Width::One, ".z"),
        ],
        width: Width::Three,
        code: "{style}({position} * {scale}, {detail}, {rough})",
        needs: &["noise"],
        ..PLAIN
    },
    Kind {
        word: "checker",
        title: "Checkers",
        group: "Patterns",
        about: "Squares that are 0 and 1 in turn",
        also: "chess tiles grid",
        inputs: &[UV, number("count", "How Many", &[8.0])],
        width: Width::One,
        code: "graph_checker({uv} * {count})",
        needs: &["checker"],
        ..PLAIN
    },
    Kind {
        word: "lines",
        title: "Lines",
        group: "Patterns",
        about: "Lines with smooth edges wherever the value is a whole number",
        also: "stripes grid rings wire",
        inputs: &[
            number("x", "Value", &[0.0]),
            share("width", "Width", &[0.1]),
            share("soft", "Softness", &[0.02]),
        ],
        width: Width::One,
        code: "graph_line({x}, {width}, {soft})",
        needs: &["line"],
        ..PLAIN
    },
    // ---- Math ----
    two("add", "Add", "A + B", "plus sum", SUM, "({a} + {b})"),
    two(
        "subtract",
        "Subtract",
        "A - B",
        "minus difference",
        SUM,
        "({a} - {b})",
    ),
    two(
        "multiply",
        "Multiply",
        "A × B",
        "times product",
        PRODUCT,
        "({a} * {b})",
    ),
    Kind {
        needs: &["divided"],
        ..two(
            "divide",
            "Divide",
            "A / B, and 0 where B is 0",
            "quotient",
            PRODUCT,
            "({a} * graph_one_over_{count}({b}))",
        )
    },
    two(
        "power",
        "Power",
        "A to the power of B. Below zero A counts as zero",
        "pow exponent",
        &[any("a", "A", &[1.0]), any("b", "B", &[2.0])],
        "pow(max({a}, {any}(0.0)), {b})",
    ),
    two(
        "least",
        "Smaller",
        "The smaller of the two",
        "min minimum",
        SUM,
        "min({a}, {b})",
    ),
    two(
        "greatest",
        "Greater",
        "The greater of the two",
        "max maximum",
        SUM,
        "max({a}, {b})",
    ),
    Kind {
        needs: &["divided"],
        ..two(
            "rest",
            "Rest",
            "What is left of A when B is taken away as often as it goes",
            "modulo fmod remainder",
            PRODUCT,
            "({a} - {b} * floor({a} * graph_one_over_{count}({b})))",
        )
    },
    Kind {
        word: "mix",
        title: "Mix",
        about: "From A to B by a share",
        also: "lerp blend interpolate",
        inputs: &[
            any("a", "A", &[0.0]),
            any("b", "B", &[1.0]),
            share("share", "Share", &[0.5]),
        ],
        code: "mix({a}, {b}, {share})",
        ..PLAIN
    },
    Kind {
        word: "clamp",
        title: "Clamp",
        about: "Not below one value and not above another",
        also: "limit saturate",
        inputs: &[
            any("x", "Value", &[0.0]),
            any("low", "Least", &[0.0]),
            any("high", "Most", &[1.0]),
        ],
        code: "min(max({x}, {low}), {high})",
        ..PLAIN
    },
    Kind {
        word: "smoothstep",
        title: "Smooth Step",
        about: "0 below one value, 1 above another, and a soft way between them",
        also: "threshold ramp contrast",
        inputs: &[
            any("x", "Value", &[0.0]),
            any("low", "From", &[0.0]),
            any("high", "To", &[1.0]),
        ],
        code: "graph_ease_{count}(({x} - {low}) * graph_one_over_{count}({high} - {low}))",
        needs: &["divided", "ease"],
        ..PLAIN
    },
    Kind {
        word: "remap",
        title: "Remap",
        about: "What goes from one value to another then goes from a third to a fourth",
        also: "range scale fit",
        inputs: &[
            any("x", "Value", &[0.0]),
            any("low", "From", &[0.0]),
            any("high", "To", &[1.0]),
            any("new_low", "New From", &[0.0]),
            any("new_high", "New To", &[1.0]),
        ],
        code: "({new_low} + ({x} - {low}) * graph_one_over_{count}({high} - {low}) * ({new_high} - {new_low}))",
        needs: &["divided"],
        ..PLAIN
    },
    Kind {
        word: "choose",
        title: "Choose",
        about: "One value where A is greater than B, and another one elsewhere",
        also: "if compare branch step select",
        inputs: &[
            number("a", "A", &[0.0]),
            number("b", "B", &[0.5]),
            any("then", "If Greater", &[1.0]),
            any("else", "If Not", &[0.0]),
        ],
        code: "select({else}, {then}, {a} > {b})",
        ..PLAIN
    },
    one(
        "invert",
        "1 -",
        "1 minus the value",
        "one minus complement",
        "({any}(1.0) - {x})",
    ),
    one(
        "saturate",
        "0 to 1",
        "Not below 0 and not above 1",
        "clamp01",
        "clamp({x}, {any}(0.0), {any}(1.0))",
    ),
    one(
        "absolute",
        "Without Sign",
        "The value without its sign",
        "abs",
        "abs({x})",
    ),
    one(
        "negative",
        "Negative",
        "The value with the other sign",
        "negate minus",
        "(-{x})",
    ),
    one(
        "sine",
        "Sine",
        "A wave from -1 to 1 for every 6.28",
        "sin wave",
        "sin({x})",
    ),
    one(
        "cosine",
        "Cosine",
        "The same, a quarter ahead",
        "cos wave",
        "cos({x})",
    ),
    one(
        "fraction",
        "Fraction",
        "What comes after the point",
        "frac fract",
        "fract({x})",
    ),
    one(
        "floor",
        "Round Down",
        "The next whole number below",
        "floor steps",
        "floor({x})",
    ),
    one(
        "round",
        "Round",
        "The next whole number",
        "nearest",
        "round({x})",
    ),
    one(
        "root",
        "Square Root",
        "The square root. Below zero it is zero",
        "sqrt",
        "sqrt(max({x}, {any}(0.0)))",
    ),
    one("sign", "Sign", "-1, 0 or 1", "", "sign({x})"),
    one(
        "exponential",
        "Exponential",
        "e to the power of the value",
        "exp",
        "exp(min({x}, {any}(60.0)))",
    ),
    Kind {
        width: Width::One,
        ..two(
            "dot",
            "Same Direction",
            "1 for two directions that are the same, 0 at a right angle, -1 for opposite ones",
            "dot product cosine",
            ARROWS,
            "dot({a}, {b})",
        )
    },
    Kind {
        width: Width::Three,
        ..two(
            "cross",
            "Across",
            "The direction that is at a right angle to both",
            "cross product",
            ARROWS,
            "cross({a}, {b})",
        )
    },
    Kind {
        width: Width::Three,
        needs: &["unit"],
        ..two(
            "normalize",
            "Length of 1",
            "The same direction with a length of 1",
            "normalize unit",
            &[input(
                "x",
                "Value",
                Width::Three,
                Usual::Numbers(&[0.0, 1.0, 0.0]),
            )],
            "graph_unit({x})",
        )
    },
    Kind {
        width: Width::One,
        ..two(
            "distance",
            "Distance",
            "How far two places are apart",
            "length",
            &[
                WORLD,
                input("to", "To", Width::Three, Usual::Numbers(&[0.0, 0.0, 0.0])),
            ],
            "distance({position}, {to})",
        )
    },
    Kind {
        word: "split",
        title: "Split",
        about: "Each number by itself",
        also: "break component mask swizzle channel",
        inputs: &[input(
            "x",
            "Value",
            Width::Four,
            Usual::Numbers(&[0.0, 0.0, 0.0, 0.0]),
        )],
        outputs: &[
            port("x", "X, Red", Width::One, ".x"),
            port("y", "Y, Green", Width::One, ".y"),
            port("z", "Z, Blue", Width::One, ".z"),
            port("w", "W, Alpha", Width::One, ".w"),
        ],
        width: Width::Four,
        code: "{x}",
        ..PLAIN
    },
    Kind {
        word: "join",
        title: "Join",
        about: "Several numbers as one value",
        also: "append combine make vector",
        inputs: &[
            number("x", "X, Red", &[0.0]),
            number("y", "Y, Green", &[0.0]),
            number("z", "Z, Blue", &[0.0]),
            number("w", "W, Alpha", &[1.0]),
        ],
        outputs: &[
            port("out", "Three", Width::Three, ".xyz"),
            port("two", "Two", Width::Two, ".xy"),
            port("four", "Four", Width::Four, ""),
        ],
        width: Width::Four,
        code: "vec4<f32>({x}, {y}, {z}, {w})",
        ..PLAIN
    },
    Kind {
        word: "code",
        title: "Own Code",
        about: "Lines of WGSL that end with `return`. They know their inputs by name, and `at`",
        also: "custom function script expression hlsl wgsl",
        options: &[
            Opt {
                name: "takes",
                title: "Inputs",
                usual: "x number",
                choice: Choice::Names,
            },
            words(
                "gives",
                "Gives",
                "number",
                &[
                    ("number", "1"),
                    ("two", "2"),
                    ("vector", "3"),
                    ("color", "4"),
                ],
            ),
            Opt {
                name: "code",
                title: "Code",
                usual: "return x;",
                choice: Choice::Code,
            },
        ],
        ..PLAIN
    },
    // ---- Layers ----
    Kind {
        word: "height_blend",
        title: "Blend by Height",
        group: "Layers",
        about: "B comes first where it is high and A is low, as sand fills the gaps between stones",
        also: "heightlerp height lerp splat",
        inputs: &[
            number("a", "Height of A", &[0.5]),
            number("b", "Height of B", &[0.5]),
            share("share", "Share of B", &[0.5]),
            share("soft", "Softness", &[0.1]),
        ],
        width: Width::One,
        code: "graph_by_height({a}, {b}, {share}, {soft})",
        needs: &["by_height"],
        ..PLAIN
    },
    Kind {
        word: "on_top",
        title: "On Top",
        group: "Layers",
        about: "Where a surface faces some way in the world, such as up for snow or dust",
        also: "snow moss dust world aligned blend slope mask",
        inputs: &[
            NORMAL,
            input(
                "way",
                "Direction",
                Width::Three,
                Usual::Numbers(&[0.0, 1.0, 0.0]),
            ),
            share("amount", "How Much", &[0.5]),
            share("soft", "Softness", &[0.2]),
            number("uneven", "Uneven By", &[0.0]),
        ],
        width: Width::One,
        code: "graph_on_top({normal}, {way}, {amount}, {soft}, {uneven})",
        needs: &["unit", "on_top"],
        ..PLAIN
    },
    Kind {
        word: "add_relief",
        title: "Add Reliefs",
        group: "Layers",
        about: "Two normals of the same surface as one",
        also: "combine blend normals detail",
        inputs: &[
            Input {
                name: "a",
                title: "A",
                ..NORMAL
            },
            Input {
                name: "b",
                title: "B",
                ..NORMAL
            },
        ],
        width: Width::Three,
        code: "graph_unit({a} + {b} - at.normal)",
        needs: &["unit"],
        ..PLAIN
    },
    Kind {
        word: "bump",
        title: "Relief from Height",
        group: "Layers",
        about: "A normal from how high a pattern is, in metres",
        also: "normal from height bump derivative",
        inputs: &[
            number("height", "Height", &[0.0]),
            number("strength", "Strength", &[1.0]),
            NORMAL,
        ],
        width: Width::Three,
        code: "graph_bump(at.world, {normal}, {height} * {strength})",
        needs: &["unit", "bump"],
        points: false,
        ..PLAIN
    },
    Kind {
        word: "hue",
        title: "Hue",
        group: "Layers",
        about: "Turns a color around the wheel of colors and keeps how bright it is. 1 is all the way around",
        also: "shift rotate color tint variation",
        inputs: &[
            color("color", "Color", &[0.8, 0.8, 0.8]),
            number("turn", "Turned", &[0.0]),
        ],
        width: Width::Three,
        code: "graph_hue({color}, {turn})",
        needs: &["hue"],
        ..PLAIN
    },
    Kind {
        word: "saturation",
        title: "Saturation",
        group: "Layers",
        about: "How colorful a color is: 0 is gray and 1 as it was",
        also: "desaturate gray grayscale luminance brightness",
        inputs: &[
            color("color", "Color", &[0.8, 0.8, 0.8]),
            number("amount", "Saturation", &[0.0]),
        ],
        width: Width::Three,
        code: "mix(vec3<f32>(dot({color}, vec3<f32>(0.2126, 0.7152, 0.0722))), {color}, {amount})",
        ..PLAIN
    },
];

pub fn kind_of(word: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|kind| kind.word == word)
}

/// Every kind of node in words, for whoever writes a material without the menu.
pub(crate) fn describe() -> String {
    use std::fmt::Write as _;

    let count = |width| match width {
        Width::Any => "any",
        Width::One => "1",
        Width::Two => "2",
        Width::Three => "3",
        Width::Four => "4",
    };
    let mut text = "-- Kinds of nodes. An input has a wire in `in` or a value in `set`, and options are in \
                    `set` as\n-- well. In brackets: how many numbers it is, and what it is without a \
                    wire.\n"
        .to_owned();
    for kind in KINDS {
        let _ = write!(
            text,
            "--\n-- {}: {}.",
            kind.word,
            kind.about.trim_end_matches('.')
        );
        for input in kind.inputs {
            let usual = match input.usual {
                Usual::Numbers(numbers) => {
                    let numbers = numbers.iter().map(f32::to_string);
                    numbers.collect::<Vec<_>>().join(" ")
                }
                Usual::Surface(_, name) => name.to_lowercase(),
                Usual::Nothing => "nothing".to_owned(),
            };
            let _ = write!(
                text,
                "\n--   in {} ({}; {usual})",
                input.name,
                count(input.width)
            );
        }
        for option in kind.options {
            let choice = match option.choice {
                Choice::Words(all) => {
                    let all = all.iter().map(|(word, _)| *word);
                    all.collect::<Vec<_>>().join(" | ")
                }
                Choice::Parameter => "the name of a parameter".to_owned(),
                Choice::Picture => "the name of a parameter, or a file".to_owned(),
                Choice::Code => "lines of WGSL".to_owned(),
                Choice::Names => "names, each with how many numbers it has".to_owned(),
            };
            let _ = write!(text, "\n--   option {}: {choice}", option.name);
        }
        let outputs = kind.outputs.iter().map(|port| port.name);
        let outputs = outputs.collect::<Vec<_>>().join(", ");
        if !outputs.is_empty() {
            let _ = write!(text, "\n--   gives {outputs}");
        }
        text.push('\n');
    }
    text
}

/// The inputs of a node, with those of its own that somebody named.
pub fn inputs_of(node: &Node) -> Vec<(String, Input)> {
    let Some(kind) = kind_of(&node.kind) else {
        return Vec::new();
    };
    let given = (kind.inputs.iter()).map(|input| (input.name.to_owned(), *input));
    let named = names_of(node).unwrap_or_default().into_iter();
    given
        .chain(named.map(|(name, width)| (name, input("", "", width, Usual::Numbers(&[0.0])))))
        .collect()
}

pub fn outputs_of(node: &Node) -> &'static [Port] {
    kind_of(&node.kind).map_or(&[], |kind| kind.outputs)
}

/// The inputs of own code, from text such as `height number, tint color`.
pub(crate) fn names_of(node: &Node) -> Result<Vec<(String, Width)>, String> {
    if node.kind != "code" {
        return Ok(Vec::new());
    }
    let mut all: Vec<(String, Width)> = Vec::new();
    let takes = node.text("takes");
    for part in takes.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (name, width) = part.split_once(' ').unwrap_or((part, "number"));
        let mut letters = name.chars();
        let good = letters.next().is_some_and(|c| c.is_ascii_alphabetic())
            && letters.all(|c| c.is_ascii_alphanumeric() || c == '_')
            && name != "at";
        if !good {
            return Err(format!("an input cannot be called `{name}`"));
        }
        let width = match width.trim() {
            "number" => Width::One,
            "two" => Width::Two,
            "vector" => Width::Three,
            "color" => Width::Four,
            _ => {
                return Err(format!(
                    "`{name}` needs one of number two vector color after it"
                ));
            }
        };
        if all.iter().any(|(known, _)| known == name) {
            return Err(format!("two inputs are called `{name}`"));
        }
        all.push((name.to_owned(), width));
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_node_is_described_and_uses_what_it_has() {
        let mut words = std::collections::BTreeSet::new();
        for kind in KINDS {
            let word = kind.word;
            assert!(words.insert(word), "{word} is there twice");
            assert!(!kind.title.is_empty() && !kind.about.is_empty(), "{word}");
            if word == OUTPUT {
                continue;
            }
            assert!(GROUPS.contains(&kind.group), "{word}: {}", kind.group);
            assert!(!kind.outputs.is_empty(), "{word}");
            for input in kind.inputs {
                let used = kind.code.contains(&format!("{{{}}}", input.name));
                assert!(used, "{word} does not use {}", input.name);
                assert!(!input.title.is_empty(), "{word}: {}", input.name);
            }
            for need in kind.needs {
                assert!(crate::library::part(need).is_some(), "{word}: {need}");
            }
            let row = format!("| `{word}` | {} | {} |", kind.title, kind.about);
            assert!(DOCS.contains(&row), "MATERIALS.md does not say: {row}");
        }
    }

    const DOCS: &str = include_str!("../docs/MATERIALS.md");

    #[test]
    fn the_examples_of_the_docs_are_materials() {
        let examples = DOCS.split("```json\n").skip(1);
        let examples = examples.map(|part| part.split("```").next().unwrap());
        let files: Vec<_> = examples
            .map(|text| crate::MaterialFile::from_json(text).unwrap())
            .collect();
        let [nodes, instance] = files.try_into().unwrap();
        let (def, wrong) = instance.unfold(|_| Ok(nodes.clone())).unwrap();
        assert_eq!(wrong, [""; 0]);
        crate::compile(&def, false).unwrap();
    }

    #[test]
    fn own_code_names_its_inputs() {
        let mut node = Node::new(1, "code", [0.0; 2]);
        let mut takes = |text: &str| {
            let text = crate::Value::Text(text.to_owned());
            node.set.insert("takes".to_owned(), text);
            names_of(&node)
        };
        let all = takes("height number, tint color,  way vector,plain").unwrap();
        let widths: Vec<Width> = all.iter().map(|(_, width)| *width).collect();
        use Width::{Four, One, Three};
        assert_eq!(widths, [One, Four, Three, One]);
        assert!(takes("2x number").unwrap_err().contains("`2x`"));
        assert!(
            takes("a number, a color")
                .unwrap_err()
                .contains("two inputs")
        );
        assert!(takes("a matrix").unwrap_err().contains("number two vector"));
    }
}
