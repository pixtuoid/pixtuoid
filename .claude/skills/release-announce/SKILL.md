---
name: release-announce
description: Prepare a pixtuoid release's announcements for every platform it belongs on — X, Threads, Bluesky, Mastodon, 即刻, Reddit, 小红书, V2EX, Hacker News, Bilibili/YouTube Shorts, This Week in Rust, Terminal Trove, awesome lists, Product Hunt — as per-platform drafts or fact sheets for the maintainer to review and post. Use it after a version ships, or whenever someone asks to announce, promote or post about a release ("发版宣传", "写发布帖", "post v0.22 on reddit/小红书/X", "announce the new version"), even when only one platform is named.
---

# Release announcements

A release reaches people only through the communities that care about it, and
each one punishes a post that reads like an ad or ignores its rules. This skill
turns one release into what each platform should get, and stops there: the
maintainer reviews everything, and nothing is posted without their explicit OK
for that post.

Platform limits, rules and sources live in
[`references/platforms.md`](references/platforms.md). Read it before drafting.

## 1. Gather the facts

From the release itself, never from memory:
- the version's changelog entry, the release page URL and its install commands
  (each package manager it ships through);
- the media already made for it: README images and GIFs, site clips, release
  assets;
- `history.md` beside this file: where earlier releases were posted and when;
- `project.md` beside this file: why the project exists, its voice, where its
  verified behaviour lives, what not to mention, and the maintainer's approved
  posts. Write from it; it is what makes a first draft come out right.

Announce only once every install command a post names serves the new version:
a reader who installs through a channel that lags (Homebrew's autobump, the
repo's `docs/CONTRIBUTING.md` "Homebrew") gets the old version and none of
what the post promised.

## 2. Pick what a user gets today

Keep only what a person can use the day they install this version, at most
three items, each said as what they can now do, not what changed inside.

Drop:
- groundwork for something not shipped yet (it reads as a broken promise until
  that thing ships);
- refactors, test or CI work, dependency bumps;
- fixes a user could not have noticed.

If nothing survives, the release gets no announcement, and say so.

Check every claim about how the product looks or behaves against its code or
docs before it goes in a draft: a vivid detail from memory ("its hand goes up
when it needs you") is the one readers try first, and the one that's wrong.

A draft speaks in the maintainer's voice, so it holds no story, motive or
experience they haven't told you. A backstory ("I kept losing track of…")
comes from their own words, or the draft goes without one.

## 3. Choose the platforms

Three tiers, by what the release carries (opinion, from each platform's rules):

| Tier | When | Platforms |
|---|---|---|
| Feed | a release with something a user can see or do | X, Threads, Bluesky, Mastodon, 即刻 |
| Community | a release worth a discussion, rotating so no community hears from us every time | Reddit (one subreddit per post, r/rust for Rust-relevant work, which also feeds This Week in Rust), 小红书, V2EX, Bilibili, YouTube Shorts |
| Once | the first full post, or a major overhaul | Show HN, Product Hunt, Terminal Trove, awesome lists |

Check `history.md`: a community that heard from us recently is skipped, and so
is a once-only platform already used unless this is a major overhaul that meets
that platform's relaunch rule in the reference; give the reason either way.

## 4. Write per platform

Each platform gets its own text: no two posts share wording, which X treats as
spam and every community reads as a copy-paste (opinion).

What each one gets depends on who may write it (the table in the reference):
- **Human-only platforms** (HN, V2EX, This Week in Rust, awesome-claude-code):
  a fact sheet and an outline, never a finished post. The maintainer writes it
  in their own words.
- **Chinese platforms** (小红书, 即刻, B站): a draft in natural Chinese. The
  labelling regulation in the reference applies to whoever publishes: a post
  that goes up as generated text is declared and carries the platform's AI
  label. Name it once; the maintainer decides what is published.
- **Reddit**: every tool here is blocked from it, the Claude Chrome extension
  included ("not allowed due to safety restrictions"; opinion, observed 2026-11-03). Ask the maintainer to
  paste each target subreddit's rules page, draft to them, and leave the
  posting to the maintainer. If the rules ban AI-written posts, treat it as
  human-only.
- **Feed platforms**: a ready draft inside the platform's limits.

Write it the way the maintainer would post it, in the register the project
file sets: tidy and conversational, a short paragraph of what it is, then a
plain list of what's new. Lists and spoken phrasing are fine; what gives
generated text away is sameness and gloss (opinion, from what reads as written
by a person):
- mirrored clauses, "not X, but Y", and a closing line that sums up the post;
- a slogan-like tagline;
- stock words: seamless, cozy, delightful, game-changer, elevate, effortless,
  and in Chinese 不仅……更……, 赋能, 一站式, 排比句;
- em dashes in casual English.
Use concrete things the reader can picture (a `?` over a head, the sign by the
door).

For every post:
- lead with what someone can do now, in plain words;
- no marketing language, no superlatives, no "!", no asking for upvotes or
  stars;
- one link, placed where the reference's link table puts it;
- the project file's alt text on every image and video that takes it.

### Media

Make one file per shape a chosen platform needs, from the release's own demo:
- the demo's own ratio, silent, for X (a GIF ≤1280 px wide), Bluesky, Mastodon
  and Reddit; an MP4 wherever a GIF isn't native (Threads);
- 3:4 with a Chinese title band for 小红书, as the cover still and the video;
- 9:16 or 1:1 for Shorts, 16:9 for B站, both with the project's own audio.

Reach a shape by padding and integer nearest-neighbour scaling only: a
fractional resample smears pixel art. The first frame is the cover on
Mastodon web and 小红书 (and, opinion, on B站 and Shorts), so pick one that explains itself, and
every word on a band is a claim, verified like the draft's. Look at each file
after the platform re-encodes it, and never ship one it will reject.

## 5. Check it yourself, then review, then post

Before the maintainer sees anything, go through every draft once against the
project file and the reference, and fix what fails:
- it opens with the project's why, in its voice, and reads like the approved
  posts;
- every behaviour it describes is in the project file's verified list, or you
  just checked it in the code;
- it holds no story or motive the maintainer didn't give;
- it names nothing on the project file's not-to-mention list, and nothing a
  user can't use today;
- it fits the platform's limits, and its media file passes them;
- no two platforms share wording.

The maintainer's time goes on taste, not on catching these.

Show the maintainer every draft and fact sheet together, grouped by tier, each
with its target, character count, media file and any rule it depends on.

Give a schedule with the drafts: each platform at its time in the reference,
staggered so each post's first hours stay free for replies, which is where
X, Threads and HN rank a post (opinion).

Posting:
- by the maintainer, or by you only after their explicit OK for that one post;
- never through X's API (it requires the account's "Automated" label);
- never two subreddits on the same day.

Login, captchas and 2FA are the maintainer's to do.

## 6. Record it

After each post goes up:
- append a line to `history.md`: date, version, platform (and
  subreddit), URL;
- add the text as posted to the project file's approved posts, keeping the
  newest two per platform.

Every correction the maintainer made on the way, a tone, a claim, a thing not
to mention, goes into the project file in the same step, so the next release
doesn't need it said again.
