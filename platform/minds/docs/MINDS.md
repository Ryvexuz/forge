# Minds

A `.bsmind` file says what a character of a game does and when. It is JSON: a tree of nodes. What has
its usual value can be left out.

```json
{
  "format": "mind",
  "version": 1,
  "root": {
    "do": "first",
    "children": [
      {
        "do": "all", "name": "Flee", "when": ["target", "health < 20"],
        "children": [
          { "do": "find", "key": "cover", "within": [3, 15], "hidden_from": "target" },
          { "do": "go", "to": "cover", "speed": 5 },
          { "do": "wait", "seconds": 4, "spread": 1 }
        ]
      },
      { "do": "task", "task": "strike", "when": ["distance target < 1.8"], "cooldown": 1 },
      { "do": "go", "name": "Chase", "to": "target", "when": ["target"], "near": 1.5, "speed": 4 },
      {
        "do": "all", "name": "Patrol",
        "children": [
          { "do": "find", "key": "spot", "within": [2, 8] },
          { "do": "go", "to": "spot" },
          { "do": "wait", "seconds": 2, "spread": 1 }
        ]
      }
    ]
  }
}
```

Every node goes on for some time, and then it has succeeded or failed. The root begins again after
its end. If it had nothing to do, that is a tenth of a second later.

## What every node has

| Field | Usual | Meaning |
|---|---|---|
| `do` | | One of the words below |
| `name` | none | For people |
| `when` | `[]` | Tests. It only begins while all of them hold, and it is stopped and has failed when one no longer does |
| `keep` | false | Once begun it goes on to its end, whatever becomes of `when` |
| `chance` | 1 | How likely it begins when it could |
| `cooldown` | 0 | Seconds from its end until it may begin again |
| `limit` | 0 | Seconds after which it is stopped and has failed. 0 is no limit |
| `again` | 1 | How many times it is done, `always`, `until it fails` or `until it succeeds`. A number ends with the first failure |
| `counts` | `as it is` | `inverted`, `success` or `failure`: what its end counts as |
| `during` | `[]` | Tasks beside it, such as `{ "task": "aim", "every": 0.5 }`. The first time is at its beginning |

## Going through others

| `do` | Other fields | Meaning |
|---|---|---|
| `first` | `children` | The first that can. While it goes on, one further up takes over as soon as its `when` begins to hold. Fails when all have |
| `all` | `children` | One after the other. Fails with the first that does |
| `random` | `children`, `weights` | One by chance. If it fails, one of the others |
| `best` | `children`, `scores`, `loyal` | The one with the highest score. The one that goes on is only left for one that is better by `loyal` (0.1). If it fails, the next best |
| `together` | `children`, `until` | All at the same time, until `all` have succeeded or one has failed, until `any` has succeeded, or until the first of them, the `main` one, is over. With `main` the others begin again |
| `mind` | `file` | The tree of another file, by its path from the folder of this one |

`scores` has a list for each child. An entry such as
`{ "of": "distance target", "from": 20, "to": 2, "shape": "late" }` is 0 at `from` and 1 at `to`.
`shape` is `straight`, `late` (slow at first), `early` (fast at first) or `soft` (slow at both ends). All
entries of a child are multiplied, so one that is 0 rules it out. A child with an empty list has 1.

## Doing something

| `do` | Other fields | Meaning |
|---|---|---|
| `wait` | `seconds` (1), `spread` (0) | Some seconds, up to `spread` more or less |
| `go` | `to`, `near` (0.5), `speed`, `away` (0) | Walks there and follows what moves. With `away` it goes away until it is so many metres off. Fails if no way leads there |
| `face` | `to`, `within` (5), `speed` (360) | Turns, in degrees and degrees per second |
| `animate` | `parameter`, `value` | Sets a parameter of the animation graph, or fires a trigger where there is no value |
| `play` | `clip`, `blend` (0.15) | Plays a clip, and is over with it |
| `sound` | `sound` | Plays a sound where the character is |
| `set` | `key`, `value` | Remembers something. Without a value it forgets it |
| `tell` | `event`, `value`, `to` | Tells the scripts of this character, or those of the one under a name |
| `task` | `task`, `with` | A function of the character's script. It goes on for as long as that waits, and has failed if it returns `false` |
| `find` | `key` and those below | Looks for a good place and remembers it. Fails if there is none |
| `nothing` | | Succeeds |

`to` is a name or a point `[x, y, z]`.

### A good place

| Field | Usual | Meaning |
|---|---|---|
| `around` | itself | A name or a point |
| `within` | `[0, 10]` | The nearest and the furthest, in metres |
| `hidden_from` | none | The one under this name cannot see somebody there |
| `seeing` | none | From there that one is in sight |
| `near`, `away_from` | none | Better the nearer to it, and the further from it |
| `apart` | 0 | Metres to where others of this kind are or go |
| `tries` | 64 | How many places are looked at. The best come first, and it ends with the first that will do |

## Tests

`health < 20` compares what is known under `health`; there are `=`, `!=`, `<`, `<=`, `>` and `>=`. `target`
alone holds when there is something under that name that is neither `false` nor 0, and `not target` when
there is not. With what is not there, only `!=` and `not` hold.

In front of a name there can be

- `distance`: metres to what is under it,
- `sees`: whether nothing is in between,
- `reaches`: whether a way leads there,
- `age`: seconds since the value under it changed.

What is known changes at any time and is looked at right away. These four are looked at ten times a
second.

## Senses

`SensesDef` says whom a character can see and hear. Somebody in sight is noticed after `notice` seconds
at the end of the range, and sooner the nearer they are. A glimpse is not enough and fades. Whoever is
out of sight is remembered for `remember` seconds, with the place where they were last. A noise that
something is in the way of only carries half as far. In a crowd a character looks at the nearest four
each time and at four of the others in turn.

In a game a level has them as `senses`, and what they find out is known under `target`, `target_seen`,
`target_at` and `heard_at`. The scripts of the character get the events `sees`, `loses`, `forgets` and
`hears`.
