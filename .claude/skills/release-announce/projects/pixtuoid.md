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
"Your AI coding agents, visualized as pixel-art coworkers in a terminal office."
(README.)

## Verified behaviour to describe (README feature table and code)
- Coworkers type, raise a `?` when they need you, nap under little z's, and
  walk between desks; an idle one wanders off its desk.
- Agents in the same working directory wear the same colours.
- Each desk's monitor glows with the tool in use; paper piles up as a session
  uses tokens.
- A cat or dog per floor roams and sleeps near idle agents; click it and
  hearts float up.
- Day turns to night outside, the weather changes, each theme restyles it.
- A lofi soundtrack made in code follows time, weather and activity.
- `pixtuoid floating`: the office in a frameless, always-on-top window.
- Two looks: the pixel-art cutaway on terminals that show images, the
  half-block classic everywhere else.

## Voice
- Tidy and conversational, not loose: normal capitalisation, first person, a
  short paragraph of what it is, then a list of what's new. Lists and spoken
  phrasing stay. Too stiff reads as a release note; too loose (all lowercase,
  fragments, "been building…") reads as trying.
- No marketing words, no "!", no superlatives.
- Chinese: natural spoken Chinese, not translated English; 小红书 may use its
  usual emoji section headers and `·` lists.
- Nothing should read as obviously AI-written.

## Not to mention
- Groundwork for things not shipped: `pixtuoid serve` and the iOS app, until
  the app launches.
- Internal work: refactors, CI, test harness, counting fixes users can't see.

## Media
The demo is the README's `docs/images/demo.gif` (the cutaway, 1536×1024).
Re-check the alt text against it whenever it is re-rendered.

- Alt, short: Animated pixel-art office: small coworkers type at their desks
  under name plates, a ? pops up over the ones waiting for approval, and the
  city outside turns from day to night.
- Alt, long: A top-down pixel-art office in a terminal. A new coworker steps
  out of the elevator and takes a desk. A dozen small round characters sit at
  monitors under name plates like cc-api-87a5; two have a yellow ? over their
  heads, and the sign in the corner reads "2 agents need you!". One naps under
  a little z. Through the tall windows the skyline goes from blue sky to dusk
  to night with lit windows. A lounge, a pantry and plants fill the left side,
  and the bottom bar lists the tools in use: Bash, Grep, Read, Write.

## Install channels
Homebrew (`brew install pixtuoid`) and npm (`npm install -g pixtuoid`). Wait
for Homebrew's autobump before posting.

## Approved posts
The maintainer's final text for each platform, newest first, as the model for
the next draft. Add each one after it goes up.
