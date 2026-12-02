---
name: release-announce
description: Prepare a pixtuoid release's announcements for every platform it belongs on — X, Threads, Bluesky, Mastodon, 即刻, Reddit, 小红书, V2EX, Hacker News, Bilibili/YouTube Shorts, Terminal Trove, awesome lists, Product Hunt — as per-platform drafts or fact sheets for the maintainer to review and post. Use it after a version ships, or whenever someone asks to announce, promote or post about a release ("发版宣传", "写发布帖", "post v0.22 on reddit/小红书/X", "announce the new version"), even when only one platform is named.
---

# Release announcements

This skill turns one release into what each platform should get, within that
platform's rules, and stops there: the maintainer reviews everything, and
nothing is posted without their explicit OK for that post.

Platform limits, rules and sources live in
[`references/platforms.md`](references/platforms.md). Read it before drafting.

## 1. Gather the facts

From the release itself, never from memory:
- the version's changelog entry, the release page URL, and the install command
  for each channel the project file names;
- the media already made for it, as the release's tag has it, since `main`
  moves on: the README's images and GIFs (`git show v<version>:docs/images/<file>`),
  release assets, and the site's clips, which are never committed, so render
  them in a worktree at the tag (`git worktree add <dir> v<version>`, then
  `just gen-media --only site` there);
- `history.md` beside this file: where earlier releases were posted and when;
- `project.md` beside this file: the maintainer's positions on the project.
  Write from it; it is what makes a first draft come out right.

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
| Community | a release worth a discussion, rotating (step 3's check) | Reddit, 小红书, V2EX, Bilibili, YouTube Shorts |
| Once | the first full post, or a major overhaul | Show HN, Product Hunt, Terminal Trove, awesome lists |

Check `history.md`: a community that got the previous announced release is
skipped, and so is a once-only platform already used unless this is a major overhaul that meets
that platform's relaunch rule in the reference; give the reason either way.

## 4. Write per platform

Each platform gets its own text: a community reads a shared one as a
copy-paste (opinion), and several platforms' spam rules in the reference forbid
repeating a post within that platform.

What each one gets depends on who may write it (the table in the reference):
- **Human-only platforms** (the table's "Human only" rows): a fact sheet and an
  outline, never a finished post. The maintainer writes it in their own words.
- **Labelled platforms** (the table's labelling row): a draft in Chinese. A post
  that goes up as generated text follows that row whoever publishes it: tell the
  maintainer once, with the drafts, that such a post must be declared and carry
  the platform's AI label; the maintainer decides what is published.
- **Reddit** (the table's Reddit row): ask the maintainer to paste each target
  subreddit's rules page, draft to them, and leave the posting to the
  maintainer. If the rules ban AI-written posts, treat
  it as human-only. An r/rust post is also how a release reaches This Week in
  Rust (the reference's TWiR section); when that pickup is wanted, treat the
  post as human-only.
- **Feed platforms**: a ready draft inside the platform's limits.
- **A platform the table has no row for**: a fact sheet and an outline, until
  its row is researched.

Write it the way the maintainer would post it, in the register the project
file's Voice sets. What gives generated text away is sameness and gloss
(opinion, from what reads as written by a person):
- mirrored clauses, "not X, but Y", and a closing line that sums up the post;
- a slogan-like tagline;
- stock words: seamless, cozy, delightful, game-changer, elevate, effortless,
  and in Chinese 不仅……更……, 赋能, 一站式, 排比句;
- em dashes in casual English.
Use concrete things the reader can picture, like those in the project file's
alt text.

For every post:
- open as the project file's "Why it exists" weights it for this platform, in
  plain words;
- no marketing language, no superlatives, no "!", no asking for upvotes or
  stars;
- at most one link, in the body unless the platform's section in the reference
  puts it elsewhere or rules it out;
- the project file's alt text on every image and video that takes it.

### Media

Make one file per shape the chosen platforms need, from the release's own
demo, to each platform's media and cover rules in the reference. Reach a shape
by padding and integer nearest-neighbour scaling only: a fractional resample
smears pixel art. Every word on a cover or frame is a claim, verified like the
draft's. Look at each file after the platform re-encodes it, and never ship one
it will reject.

## 5. Check it yourself, then review, then post

Before the maintainer sees anything, go through every draft once against the
project file and the reference, and fix what fails:
- it opens as "Why it exists" weights it for that platform, keeps the Voice,
  and reads like the approved posts;
- every behaviour it describes is in the project file's verified list, or you
  just checked it in the code, both at the release's tag;
- its media shows nothing the release lacks;
- it holds no story or motive the maintainer didn't give;
- it names nothing on the project file's not-to-mention list, and nothing a
  user can't use today;
- it fits the platform's limits, and its media file passes them;
- its alt text matches what its media file shows;
- no two platforms share wording.

The maintainer's time goes on taste, not on catching these.

Show the maintainer every draft and fact sheet together, grouped by tier, each
with its target, character count, media file and any rule it depends on.

Give a schedule with the drafts: each platform at its time in the reference
where it gives one, and a proposed time marked opinion where it doesn't,
staggered so each post's first hours stay free for its replies (the reference
says where replies rank a post).

Posting:
- by the maintainer, or by you only after their explicit OK for that one post;
- never in a way the platform's rules in the reference forbid.

Login, captchas and 2FA are the maintainer's to do.

## 6. Record it

After each post goes up:
- append a line to `history.md`, in its format;
- add the text as posted to the project file's approved posts, as that section
  says.

Every correction the maintainer made on the way, a tone, a claim, a thing not
to mention, goes into the project file in the same step, so the next release
doesn't need it said again.
