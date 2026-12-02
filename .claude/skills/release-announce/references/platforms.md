# Platform rules for release announcements

Researched 2026-11-03, parts re-checked 2026-12-02, from each platform's own
pages where a line cites one;
a line that cites a third party names it. A clause marked
"(opinion, search index)" came from the search tool's reading of the cited
page, not a direct fetch, and a clause marked "opinion" alone has no source
that settles it. A mark covers the clause it closes; an unmarked clause stands
on the source cited beside it. A source settles only what it says: a clause
that reasons past it ("so …") is opinion. Re-check a rule when it decides a
post; rules change.

## Who may write the text

| Platform | Text | Source |
|---|---|---|
| Hacker News | Human only: "Please don't put generated text in HN posts" | https://news.ycombinator.com/newsguidelines.html |
| V2EX | Human only: "请不要把 AI 生成的内容发送到这里" | https://www.v2ex.com/about |
| This Week in Rust | Human only: "We expect community links to be articles that were created by humans. We don't accept articles written by LLMs." | https://github.com/rust-lang/this-week-in-rust/blob/3b3fa3a67c3a61525a8fa4626230e298267577d9/README.md?plain=1#L78 |
| awesome-claude-code | Human only: recommendations "must be created by human beings" | https://github.com/hesreallyhim/awesome-claude-code/blob/3ded0a0f7560445b7858c7d08bbf3ff0aa56089c/CONTRIBUTING.md?plain=1#L51 |
| 小红书, 即刻, B站 | Generated content must be declared and carry the platform's AI label (《人工智能生成合成内容标识办法》 Art. 10, in force 2025-09-01) | https://www.cac.gov.cn/2025-03/14/c_1743654684782215.htm |
| X, Threads, Bluesky, Mastodon | No rule found against drafted text | each platform's rules below |
| Reddit | Unread: Reddit blocks every tool, the Claude Chrome extension included ("not allowed due to safety restrictions") (opinion, observed 2026-11-03). Each subreddit's rules decide | `https://old.reddit.com/r/<sub>/about/rules` |

## Limits and norms

### X
- 280 weighted chars; a URL counts 23, CJK and emoji count 2 each (https://docs.x.com/fundamentals/counting-characters).
- Media: 4 images (5 MB each), or 1 GIF (≤15 MB, ≤1280×1080, ≤350 frames, width × height × frames ≤300 million), or 1 video (H.264/AAC, 1280×720 or 720×1280) (https://docs.x.com/x-api/media/quickstart/best-practices).
- No identical or near-identical posts across accounts (https://docs.x.com/developer-terms/restricted-use-cases#automation-spam-and-auto-responses); duplicates get a spam review (https://help.x.com/en/rules-and-policies/copypasta-duplicate-content, opinion, search index).
- Post by hand. An automated account (a bot) posting through the API needs the "Automated" label and a bot bio (https://docs.x.com/developer-guidelines#requirements-for-automated-accounts); whether one maintainer-approved API post makes the project account one is unsettled (opinion).
- Hashtags: "no more than 2" per post is X's own best practice (https://help.x.com/en/using-x/how-to-use-hashtags, opinion, search index).
- Link in the body, with enough context about what's behind it (opinion, from X's head of product, Apr 2026, https://x.com/nikitabier/status/2043428612108644848, read via roboin.io).
- Replies count most: the 2023 open-sourced ranker weights a reply 13.5, a reply the author engages 75, a like 0.5 (https://github.com/twitter/the-algorithm-ml/blob/b85210863f7a94efded0ef5c5ccf4ff42767876c/projects/home/recap/README.md?plain=1#L29-L36; may have changed).
- Alt text on images and GIFs, ≤1000 chars (https://help.x.com/en/using-x/add-image-descriptions, opinion, search index); none for video, so describe a video in the text (opinion).
- Timing: weekdays 9–11am in your own local time, Tue 9am top (Buffer, 8.7M posts, https://buffer.com/resources/best-time-to-post-on-twitter-x/#key-takeaways; zone: https://buffer.com/resources/best-time-to-post-on-twitter-x/#what-time-zone-does-this-study-apply-to).

### Threads
- 500 chars, ≤5 links, 1 topic tag; the first URL becomes the preview card (https://developers.facebook.com/documentation/threads/posts).
- Images JPEG/PNG ≤8 MB, ≥320 px wide (narrower is scaled up), over 4096×4096 scaled down; video MOV/MP4 ≤300 s at 23–60 fps, so a converted demo is re-timed into that range, 9:16 recommended; carousel 2–20 (https://developers.facebook.com/documentation/threads/overview#limitations-and-specifications).
- GIFs only through GIPHY on text-only posts: convert a demo GIF to MP4 (opinion, observed).
- Meta bans posting "at very high frequencies" and engagement bait (https://transparency.meta.com/policies/community-standards/spam/).
- "Replies account for almost half of the views"; media posts that also carry text do "significantly better"; posting on weekends "may help" (https://creators.instagram.com/threads). Tagged topics "generally receive more views" (https://about.fb.com/news/2025/03/new-threads-features-more-personalized-experience-you-control/).
- The link card works only on text posts (https://developers.facebook.com/documentation/threads/posts#topic-tags--links--and-gifs): a video post carries the link as plain text (opinion). `alt_text` on images and video (https://developers.facebook.com/documentation/threads/posts/accessibility). Feed video plays muted (opinion, observed).
- A topic tag with a community, marked by a three-dot icon, leads readers from the post into that community (https://about.fb.com/news/2025/10/introducing-threads-communities-find-your-people/).

### Bluesky
- 300 graphemes (https://github.com/bluesky-social/bsky/blob/2310874c7d20d3eb4735d0e22c6f434d347a58f5/lexicons/app/bsky/feed/post.json#L16); 4 images ≤2 MB each (https://github.com/bluesky-social/bsky/blob/2310874c7d20d3eb4735d0e22c6f434d347a58f5/lexicons/app/bsky/embed/images.json#L10-L25), or up to 10 as a gallery (https://github.com/bluesky-social/bsky/blob/2310874c7d20d3eb4735d0e22c6f434d347a58f5/lexicons/app/bsky/embed/gallery.json#L10-L13); 1 MP4 ≤300 MB (https://github.com/bluesky-social/bsky/blob/2310874c7d20d3eb4735d0e22c6f434d347a58f5/lexicons/app/bsky/embed/video.json#L10-L14).
- A post has ONE embed (images, video, external, record…): a video post's link is a facet in the text, with no card (https://github.com/bluesky-social/bsky/blob/2310874c7d20d3eb4735d0e22c6f434d347a58f5/lexicons/app/bsky/feed/post.json#L24-L40).
- Hashtags as tag facets reach tag feeds (#rustlang) (opinion).
- Video takes `alt`, up to 20 WebVTT caption tracks, and `presentation:"gif"` to present it as a GIF (https://github.com/bluesky-social/bsky/blob/2310874c7d20d3eb4735d0e22c6f434d347a58f5/lexicons/app/bsky/embed/video.json#L16-L47); it autoplays (https://bsky.social/about/blog/09-11-2024-video). Users can require alt text before posting (opinion, observed).
- Timing: weekend afternoons and evenings, Sat 5pm top, the opposite of X; these times are the audience's local time (Buffer, 3M posts, https://buffer.com/resources/best-time-to-post-on-bluesky/#key-takeaways; zone: https://buffer.com/resources/best-time-to-post-on-bluesky/#best-time-to-post-on-bluesky).
- No repetitive posting; label commercial content (https://bsky.social/about/support/community-guidelines#be-authentic).

### Mastodon (fosstodon.org)
- "DO NOT post commercial promotions, or advertise" (posts of only links or excessive hashtags); "DO NOT use automated tools to post without also monitoring and/or interacting" (https://fosstodon.org/api/v1/instance/rules). "DO toot your own horn" (https://hub.fosstodon.org/coc/#conduct).
- 500 chars, URL counts 23, 4 attachments, image ≤16 MB, video ≤99 MB. English instance (https://fosstodon.org/api/v2/instance).
- Alt text on every picture and video (https://hub.fosstodon.org/coc/#conduct), which web prompts for when it's missing (opinion). Web does not autoplay GIFs (`auto_play: false`, https://github.com/mastodon/mastodon/blob/v4.7.6/app/models/user_settings.rb#L39, the setting labelled "Auto-play animated GIFs": https://github.com/mastodon/mastodon/blob/v4.7.6/config/locales/simple_form.en.yml#L245), so web viewers see frame 1 first.
- A GIF becomes a silent looping MP4, and must be under 1 MP (1280×720), so a larger demo goes as an MP4; video is re-encoded at ≤1300 kbps (https://docs.joinmastodon.org/user/posting/#media). Set a focal point, or non-16:9 previews crop badly (https://docs.joinmastodon.org/user/posting/#edit).
- No algorithm: reach is boosts and hashtags, so use 2–3 in CamelCase (#RustLang) (opinion). Tags after a blank line render as a footer (opinion, from fedi.tips).

### 即刻
- No platform rule found beyond the CAC labelling rule. Post into 1–2 matching 圈子 in a first-person "做了个…" voice with a clip and no hashtags, and reply to every comment (opinion).

### Reddit
- Subreddit rules differ and are stricter than Reddit's own, so read them at post time; one subreddit per day, never the same text to several (opinion).
- r/rust: OSI-licensed open source meets the self-promotion bar, and the post must be about Rust; lead with the Rust angle (opinion, from the r/rust wiki read through a mirror).
- The title is the whole pitch; upload video natively where allowed, add your own top comment at once (link, what, why, stack), set flair, no hashtags (opinion).

### 小红书
- Primary rules unreadable without a browser. Secondary reports say links, QR codes and contact handles that lead off the platform are punished (opinion, from unverified secondary reports): put the project name, not a URL, in the post.
- Image-first; write in Chinese (opinion).
- The feed is two columns of cover plus two title lines, so the cover carries the pitch: big Chinese text on 3:4 (1080×1440) (https://www.canva.cn/learn/xiaohongshu-note-cover, opinion, unfetched). A note has one ratio, and other images are padded white; a video's cover defaults to frame 1, so re-pick it at upload (https://www.canva.cn/learn/redbook-note-cover-design, opinion, unfetched).
- Title ≤20 chars, 5–10 topic tags at the end (opinion, from third-party tools; check the composer).

### V2EX
- 分享创造 is for an independent developer's own work (https://www.v2ex.com/help/node#go-create); marketing belongs in 推广, and repeat misplacement "可能会对账号产生影响" (https://www.v2ex.com/help/node#go-promotions).
- Plain first-person titles are the norm, "做了个 X，…" plus a concrete ask, and no hashtags (opinion, observed, not a rule).
- A topic can move node within 10 minutes (https://www.v2ex.com/help/node#move-node). The image host is paid (https://www.v2ex.com/help), so embed media by a stable URL of the demo the release uses: the one the project file names, pinned to the release's tag (`https://raw.githubusercontent.com/<owner>/<repo>/<tag>/<path>`), or the render step 5 asked the maintainer for when the tag's is stale; never a `HEAD` one. Zero-information replies get blocked or deleted (https://www.v2ex.com/about).

### Hacker News (Show HN)
- Only something people can run; title starts "Show HN"; "New features and upgrades ("Foo 1.3.1 is out") generally aren't substantive enough"; no signup wall; never ask for votes (https://news.ycombinator.com/showhn.html).
- No uppercase or exclamation points in titles; don't delete and repost (https://news.ycombinator.com/newsguidelines.html). Repost only after a significant change, about once or twice a year (moderator tips, https://news.ycombinator.com/item?id=22336638).
- The link goes in the URL field (opinion). Drop marketing language; the text field gives the backstory and what makes it different, and shows at the top of the post, or, if it doesn't, goes in as the first comment (moderator tips, https://news.ycombinator.com/item?id=22336638).
- Title tagline neutral and factual, "Don't use superlatives"; "Reply when comments start appearing", agree with something first, no booster comments (https://news.ycombinator.com/yli.html). HN shows no media and takes no hashtags (opinion, observed), so the page the URL field links has to show the demo (opinion).
- Timing: Mon 00:00 UTC had the best rate of 50+ point Show HNs (10.8%), then Sun 02:00 and Sat 19:00; competition peaks ~15:00 UTC, half-life ~24 h (one author's 188k-post analysis, https://danfking.github.io/blog/2026/04/23/show-hn-by-the-numbers/; no primary data).

### Bilibili, YouTube Shorts
- B站: unlabelled AI content gets 补标, 打回 or 下架 (https://www.bilibili.com/opus/1202507670848798745, opinion, search index).
- B站: a 4:3 cover (1200×900) for the mobile feed and 16:9 elsewhere, so keep its text central (https://www.bilibili.com/opus/517638323328040669, opinion, search index); landscape and watched with sound, the link in 简介 or a pinned comment (opinion). Sub-categories went 2025-03-07: tech goes under 科技数码 or 人工智能 (opinion, from search results); no unrelated trending tags (opinion).
- Shorts: vertical, ≤3 min, ≤1080p (https://support.google.com/youtube/answer/10059070); description URLs are not clickable, but its Related Video link is, so the link goes on that related long-form video (https://support.google.com/youtube/answer/13748639), which needs the channel's advanced feature access and a public or unlisted video of its own (https://support.google.com/youtube/answer/14075157); without them, the Short carries no link; no templated or repetitive uploads (https://support.google.com/youtube/answer/2801973).
- Shorts: only square or vertical becomes a Short (3:2 stays long-form); a Short over a minute with any copyright claim is blocked globally, so use only our own audio (https://support.google.com/youtube/answer/15424877).

### This Week in Rust
- Project/Tooling items come only from r/rust, posted under r/rust's rules (https://github.com/rust-lang/this-week-in-rust/issues/8575), and "Must be more informative than just a changelog" (https://github.com/rust-lang/this-week-in-rust/blob/3b3fa3a67c3a61525a8fa4626230e298267577d9/README.md?plain=1#L117).

### Terminal Trove
- Form or email at https://terminaltrove.com/submit/ (opinion, search index): ~100-char tagline, 2–3 standout features, what makes it different, who it's for, install per package manager, a PNG/GIF/MP4 preview, whether you're the author.

### awesome lists
- awesome-claude-code: ≥100 stars, or ≥14 days old with ongoing commits (https://github.com/hesreallyhim/awesome-claude-code/blob/3ded0a0f7560445b7858c7d08bbf3ff0aa56089c/CONTRIBUTING.md?plain=1#L15-L21); web issue form only (no PR, no `gh`; https://github.com/hesreallyhim/awesome-claude-code/blob/3ded0a0f7560445b7858c7d08bbf3ff0aa56089c/CONTRIBUTING.md?plain=1#L40-L49); 1–3 sentences, 10–500 chars (https://github.com/hesreallyhim/awesome-claude-code/blob/3ded0a0f7560445b7858c7d08bbf3ff0aa56089c/.github/ISSUE_TEMPLATE/recommend-resource.yml#L106), "not a sales pitch", no emoji (https://github.com/hesreallyhim/awesome-claude-code/blob/3ded0a0f7560445b7858c7d08bbf3ff0aa56089c/CONTRIBUTING.md?plain=1#L57); its checklist asks that the resource be specific to Claude Code (https://github.com/hesreallyhim/awesome-claude-code/blob/3ded0a0f7560445b7858c7d08bbf3ff0aa56089c/.github/ISSUE_TEMPLATE/recommend-resource.yml#L120).
- rothgar/awesome-tuis: repo ≥6 months old (https://github.com/rothgar/awesome-tuis/blob/3135b32c65c702fd74e4528bbdd03ccb67ac6d44/.github/pull_request_template.md?plain=1#L5), counted from the later of the first commit and the repo's creation date (https://github.com/rothgar/awesome-tuis/blob/3135b32c65c702fd74e4528bbdd03ccb67ac6d44/.github/src/readme_pr_repo_first_commit.py#L156-L167); alphabetical order is CI-checked (https://github.com/rothgar/awesome-tuis/blob/3135b32c65c702fd74e4528bbdd03ccb67ac6d44/.github/src/readme_pr_alphabetical.py#L2-L8).

### Product Hunt
- Tagline ≤60 chars (https://help.producthunt.com/en/articles/17834537-4-build-your-product-page#h_f639525312); square 240×240 Logo whose first frame stands alone (it animates only on hover) (https://help.producthunt.com/en/articles/17834537-4-build-your-product-page#h_1d5c3138dd); gallery 1270×760, ≥1 image, videos by link (https://help.producthunt.com/en/articles/17834537-4-build-your-product-page#h_188cde1764); pick a launch date, which goes live at midnight Pacific (https://help.producthunt.com/en/articles/17834537-4-build-your-product-page#h_d8847ff35e).
- No vote asking, bots or mass messaging (https://help.producthunt.com/en/articles/3615694-community-guidelines#h_2628263718); ≥2 months between launches, with a significant update: a new mobile app or a redesign with new functionality, not a new UI alone (https://help.producthunt.com/en/articles/484934-can-i-relaunch-my-product).
