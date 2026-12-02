# Platform rules for release announcements

Researched 2026-11-03 from each platform's own pages. A line marked
"(search index)" came from the search tool's reading of the page, not a direct
fetch, and a line marked "opinion" has no primary source. Re-check a rule when
it decides a post; rules change.

## Who may write the text

| Platform | Text | Source |
|---|---|---|
| Hacker News | Human only: "Please don't put generated text in HN posts" | https://news.ycombinator.com/newsguidelines.html |
| V2EX | Human only: "请不要把 AI 生成的内容发送到这里" | https://www.v2ex.com/about |
| This Week in Rust | Human only: "We expect community links to be articles that were created by humans. We don't accept articles written by LLMs." | https://github.com/rust-lang/this-week-in-rust/blob/main/README.md |
| awesome-claude-code | Human only: recommendations "must be created by human beings" | https://github.com/hesreallyhim/awesome-claude-code/blob/main/CONTRIBUTING.md |
| 小红书, 即刻, B站 | Generated content must be declared and carry the platform's AI label (《人工智能生成合成内容标识办法》 Art. 10, in force 2025-09-01) | https://www.cac.gov.cn/2025-03/14/c_1743654684782215.htm |
| X, Threads, Bluesky, Mastodon | No rule found against drafted text; posting through an API needs X's "Automated" label | https://docs.x.com/developer-guidelines |
| Reddit | Unread: Reddit blocks every tool fetch (opinion, observed 2026-11-03). Read each subreddit's rules in the browser before drafting | old.reddit.com/r/<sub>/about/rules |

## Limits and norms

### X
- 280 weighted chars; a URL counts 23, CJK and emoji count 2 each (https://docs.x.com/fundamentals/counting-characters).
- Media: 4 images (5 MB each), or 1 GIF (≤15 MB, ≤1280×1080, ≤350 frames), or 1 video (H.264/AAC, 1280×720 or 720×1280) (https://docs.x.com/x-api/media/quickstart/best-practices).
- No identical or near-identical posts across accounts (https://docs.x.com/developer-terms/restricted-use-cases); duplicates get a spam review (https://help.x.com/en/rules-and-policies/copypasta-duplicate-content, search index).
- Post by hand: API posting requires the account's "Automated" label and a bot bio (https://docs.x.com/developer-guidelines).
- Hashtags: "no more than 2" per post is X's own best practice (https://help.x.com/en/using-x/how-to-use-hashtags, search index).
- Link in the body, with enough context about what's behind it (X's head of product, Apr 2026, x.com/nikitabier/status/2043428612108644848, via roboin.io).
- Replies count most: the 2023 open-sourced ranker weights a reply 13.5, a reply the author engages 75, a like 0.5 (github.com/twitter/the-algorithm-ml, projects/home/recap/README.md; may have changed).
- Alt text on images and GIFs, ≤1000 chars (https://help.x.com/en/using-x/add-image-descriptions, search index); none for video, so describe a video in the text.
- Timing: weekdays 9–11am in the audience's time zone, Tue 9am top (Buffer, 8.7M posts, https://buffer.com/resources/best-time-to-post-on-twitter).

### Hashtags elsewhere
- Mastodon: hashtags are how a post is found; use 2–3 in CamelCase (#RustLang, opinion), never only links and tags (fosstodon's rule).
- Bluesky: make them tag facets so they reach tag feeds (#rustlang) (opinion).
- Threads: one topic tag per post (API limit).
- 小红书: topic tags are the norm. 即刻: no hashtags; post into a relevant 圈子. Reddit, HN, V2EX: none (opinion, from each community's norm).

### Threads
- 500 chars, ≤5 links, 1 topic tag; the first URL becomes the preview card (https://developers.facebook.com/docs/threads/posts).
- Images JPEG/PNG ≤8 MB, 320–1440 px wide; video MOV/MP4 ≤300 s, 9:16 recommended; carousel 2–20 (https://developers.facebook.com/docs/threads/overview).
- GIFs only through GIPHY on text-only posts: convert a demo GIF to MP4 (opinion, observed).
- Meta bans posting "at very high frequencies" and engagement bait (https://transparency.meta.com/policies/community-standards/spam/).
- "Replies account for almost half of the views"; media posts that also carry text do "significantly better"; posting on weekends "may help" (https://creators.instagram.com/threads). Tagged topics "generally receive more views" (about.fb.com/news/2025/03/new-threads-features-more-personalized-experience-you-control).
- The link card works only on text posts: a video post carries the link as plain text (developers.facebook.com/docs/threads/posts). `alt_text` on images and video (…/threads/posts/accessibility). Feed video plays muted (opinion, observed).
- Communities (Tech Threads among them) also surface in For You (about.fb.com/news/2025/10/introducing-threads-communities, search index).

### Bluesky
- 300 graphemes; 4 images ≤2 MB each; 1 MP4 ≤300 MB; ≤8 tags (atproto lexicons, `app/bsky/feed/post`, `embed/images`, `embed/video`).
- A post has ONE embed (images, video, external, record…): a video post's link is a facet in the text, with no card (`app/bsky/feed/post.json`).
- Video takes `alt`, up to 20 WebVTT caption tracks, and `presentation:"gif"` for a loop (`embed/video.json`); it autoplays (bsky.social/about/blog/09-11-2024-video). Users can require alt text before posting (opinion, observed).
- Timing: weekend afternoons and evenings, Sat 5pm top, the opposite of X (Buffer, 3M posts, https://buffer.com/resources/best-time-to-post-on-bluesky).
- No repetitive posting; label commercial content (https://bsky.social/about/support/community-guidelines).

### Mastodon (fosstodon.org)
- "DO NOT post commercial promotions, or advertise" (posts of only links or excessive hashtags); "DO NOT use automated tools to post without also monitoring and/or interacting" (https://fosstodon.org/api/v1/instance/rules). "DO toot your own horn" (https://hub.fosstodon.org/coc/).
- 500 chars, URL counts 23, 4 attachments, image ≤16 MB, video ≤99 MB. English instance (fosstodon.org/api/v2/instance).
- Alt text on every picture and video (CoC); web prompts when it's missing and does not autoplay GIFs (`auto_play: false`, mastodon `app/models/user_settings.rb`), so frame 1 is what most see.
- A GIF becomes a silent looping MP4; video is re-encoded at ≤1300 kbps (https://docs.joinmastodon.org/user/posting). Set a focal point, or non-16:9 previews crop badly.
- Tags after a blank line render as a footer (fedi.tips). No algorithm: reach is boosts (opinion).

### 即刻
- No platform rule found beyond the CAC labelling rule. Post into 1–2 matching 圈子 in a first-person "做了个…" voice with a clip, and reply to every comment (opinion).

### Reddit
- This Week in Rust takes Project/Tooling items only from r/rust, which must follow r/rust's rules (https://github.com/rust-lang/this-week-in-rust/issues/8575).
- Subreddit rules differ and are stricter than Reddit's own; read them live. One subreddit per day, never the same text to several (opinion).
- r/rust: OSI-licensed open source meets the self-promotion bar, and the post must be about Rust; lead with the Rust angle (opinion, from the r/rust wiki read through a mirror).
- The title is the whole pitch; upload video natively where allowed, add your own top comment at once (link, what, why, stack), set flair (opinion).

### 小红书
- Primary rules unreadable without a browser. Secondary reports say links, QR codes and contact handles that lead off the platform are punished (opinion, from unverified secondary reports): put the project name, not a URL, in the post.
- Image-first; write in Chinese (opinion).
- The feed is two columns of cover plus two title lines, so the cover carries the pitch: big Chinese text on 3:4 (1080×1440) (canva.cn/learn/xiaohongshu-note-cover). A note has one ratio, and other images are padded white; a video's cover defaults to frame 1, so re-pick it at upload (canva.cn/learn/redbook-note-cover-design).
- Title ≤20 chars, 5–10 topic tags at the end (opinion, from third-party tools; check the composer).

### V2EX
- 分享创造 is for an independent developer's own work; marketing belongs in 推广, and repeat misplacement "可能会对账号产生影响" (https://www.v2ex.com/help/node).
- Plain first-person titles are the norm, "做了个 X，…" plus a concrete ask (opinion, observed, not a rule).
- A topic can move node within 10 minutes (help/node). The image host is paid: embed media by URL, e.g. the README's (https://www.v2ex.com/help). Zero-information replies get deleted (about).

### Hacker News (Show HN)
- Only something people can run; title starts "Show HN"; "New features and upgrades ("Foo 1.3.1 is out") generally aren't substantive enough"; no signup wall; never ask for votes (https://news.ycombinator.com/showhn.html).
- No uppercase or exclamation points in titles; don't delete and repost (guidelines). Repost only after a significant change, about once or twice a year (moderator tips, https://news.ycombinator.com/item?id=22336638).
- Drop marketing language; give the backstory and what makes it different (same tips).
- Title tagline neutral and factual, "Don't use superlatives"; "Reply when comments start appearing", agree with something first, no booster comments (https://news.ycombinator.com/yli.html). HN shows no media (opinion, observed): the README's top carries the GIF.
- Timing: Sun/Mon 00:00–02:00 UTC had the best rate of 50+ point Show HNs, competition peaks ~15:00 UTC, half-life ~24 h (one author's 188k-post analysis, danfking.github.io/blog/2026/04/23/show-hn-by-the-numbers; no primary data).

### Bilibili, YouTube Shorts
- B站: unlabelled AI content gets 补标, 打回 or 下架 (https://www.bilibili.com/opus/1202507670848798745, search index).
- B站: a 4:3 cover (1200×900) for the mobile feed and 16:9 elsewhere, so keep its text central (bilibili.com/opus/517638323328040669, search index); landscape and watched with sound (opinion). Sub-categories went 2025-03-07: tech goes under 科技数码 or 人工智能; no unrelated trending tags (opinion, from search results).
- Shorts: vertical, ≤3 min, ≤1080p (https://support.google.com/youtube/answer/10059070); description URLs are not clickable (https://support.google.com/youtube/answer/13748639); no templated or repetitive uploads (https://support.google.com/youtube/answer/2801973).
- Shorts: only square or vertical becomes a Short (3:2 stays long-form); a Short over a minute with any copyright claim is blocked globally, so use only our own audio (https://support.google.com/youtube/answer/15424877). It can link a related long-form video, which is where the link goes.

### This Week in Rust
- Project/Tooling items come from r/rust only; must be "more informative than just a changelog"; no LLM-written articles (README, issue 8575).

### Terminal Trove
- Form or email at https://terminaltrove.com/submit/ (search index): ~100-char tagline, 2–3 standout features, what makes it different, who it's for, install per package manager, a PNG/GIF/MP4 preview, whether you're the author.

### awesome lists
- awesome-claude-code: ≥100 stars, or ≥14 days old with ongoing commits; web issue form only (no PR, no `gh`); 1–3 sentences, 10–500 chars, "not a sales pitch", no emoji; its checklist asks that the resource be specific to Claude Code (CONTRIBUTING.md; `.github/ISSUE_TEMPLATE/recommend-resource.yml`).
- rothgar/awesome-tuis: repo ≥6 months old (`.github/pull_request_template.md`), counted from the later of the first commit and the repo's creation date (`.github/src/readme_pr_repo_first_commit.py`); alphabetical order is CI-checked (`.github/src/readme_pr_alphabetical.py`).

### Product Hunt (an app launch)
- Tagline ≤60 chars; square 240×240 thumbnail whose first frame stands alone; gallery 1270×760, ≥2 images; video on YouTube; schedule for 12:01am PT (https://www.producthunt.com/launch/preparing-for-launch).
- No vote asking, bots or mass messaging (https://help.producthunt.com/en/articles/3615694-community-guidelines); ≥2 months between launches, and a new mobile app counts as a new launch (https://help.producthunt.com/en/articles/484934-can-i-relaunch-my-product).

## Where the link goes
| Platform | Link |
|---|---|
| X, Mastodon, V2EX | in the body |
| Threads | plain text in a media post; a card only on a text post or reply |
| Bluesky | a facet; a media post gets no card |
| Hacker News | the URL field; the backstory in your first comment |
| Reddit | the body, or your own first comment |
| 小红书 | none: the project name |
| B站 | 简介 or a pinned comment (opinion) |
| Shorts | the linked related video |

## Release-note writing
- Keep a Changelog 1.1.0: written for humans; Added, Changed, Deprecated, Removed, Fixed, Security; "commit log diffs … are full of noise" (https://keepachangelog.com/en/1.1.0/).
