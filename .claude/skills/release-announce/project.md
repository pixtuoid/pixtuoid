# pixtuoid

Read before drafting. Everything here is the maintainer's own position; add to
it only what they say.

## Why it exists
Emotional value and company (情绪价值, 陪伴): your AI coding agents become pixel
coworkers sharing an office with you. Lead with that, not with productivity or
monitoring.

Company is the reason; the use is the proof. Say both: the agents keep you
company, and one glance tells you who's working, who's waiting on you and how
much went out today. Weight by platform: 小红书, 即刻 and Threads lead with the
feeling; HN and Reddit's tech subs say plainly what it is and does first, with
the feeling in the backstory.

## What it is, in its own words
The tagline: `Cargo.toml`'s `description`, which the README and the site carry.
Quote it only in a listing field the reference gives for the project's own
line; a post's body says what it is in plain words.

## Verified behaviour to describe
`site/src/features.json`, from which the README's feature table is generated.

## Voice
- Tidy and conversational, not loose: normal capitalisation, first person, a
  short paragraph of what it is, then a list of what's new. Lists and spoken
  phrasing stay. Too stiff reads as a release note; too loose (all lowercase,
  fragments, "been building…") reads as trying.
- Chinese: natural spoken Chinese, not translated English; 小红书 may use its
  usual emoji section headers and `·` lists.
- Nothing should read as obviously AI-written.

## Not to mention
- Groundwork for things not shipped: `pixtuoid serve` and the iOS app, until
  the app launches.

## Media
A link that has to show the demo goes to the repo, whose README carries it at
the top, once the README's demo on `main` passes step 5's media check (it
shows nothing the release lacks, and the look the release ships), re-run just
before the post goes up; otherwise hold the post or ask the maintainer. A
tag's README is no substitute: its demo is a `HEAD` URL.
The demo is the README's `docs/images/demo.gif` (the cutaway, rendered by
`scripts/gen-media.py`).

- Alt, short: Animated pixel-art office: small coworkers type at their desks
  under name plates, a ? pops up beside the ones waiting for approval, and the
  city outside turns from day to a snowy night.
- Alt, long: A top-down pixel-art office in a terminal. A new coworker steps
  out of the elevator and takes a desk. A dozen small round characters sit at
  monitors under name plates like cc-api-87a5; two have a yellow ? beside their
  heads, and the sign in the corner flashes "2 agents need you!". One naps
  under a little z. Through the tall windows the skyline goes from blue sky to
  dusk to a snowy night with lit windows. A lounge, a pantry and plants fill
  the left side, and the bottom bar lists the tools in use: Bash, Grep, Read,
  Write.

## Install channels
`site/src/install.json`.

## Approved posts
The maintainer's final text for each platform, newest first, the newest two
per platform, as the model for the next draft.
