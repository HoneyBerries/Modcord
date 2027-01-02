# What makes online community rules and channel etiquette effective

## What do studies of Reddit/Discord community rules and norm-display experiments show?

### Takeaway
The one randomized field experiment found shows that visibly posting rules where people participate raises newcomer compliance and participation. Large observational Reddit work links "do this" phrasing with better attitudes toward moderators, but does not show causation, and no study found here tests rule count or length experimentally.

### Cited Findings

Norm display (Matias 2019, r/science, randomized)
- 2,190 discussions over about a month in 2016. A pinned comment greeted newcomers, said what conduct was prohibited, explained the enforcement consequence and noted that many people share the norm. — [Matias, PNAS](https://pmc.ncbi.nlm.nih.gov/articles/PMC6525516)
- Newcomers' chance of their comment complying rose 8.4 percentage points (from a 52.5% baseline in the reference case; P = 0.038). Newcomer participation rose about 70% on average. — [Matias, PNAS](https://pmc.ncbi.nlm.nih.gov/articles/PMC6525516)
- Limits: one community; behavior effects are mixed with who chose to participate; cannot show whether bad behavior moved elsewhere. — [Matias, PNAS](https://pmc.ncbi.nlm.nih.gov/articles/PMC6525516)
- The author's mechanism: norm messages work better when people know behavior is monitored and norms are consistently enforced. — [Matias, PNAS](https://pmc.ncbi.nlm.nih.gov/articles/PMC6525516)

Rule ecosystem (Fiesler et al. 2018, Reddit, descriptive)
- Of 1,000 hand-coded subreddits, 52% had rules; those with rules averaged 7.11 rules (SD 6.66). — [Fiesler et al.](https://cmci.colorado.edu/idlab/assets/bibliography/pdf/Fiesler2018.pdf)
- Restrictive ("don't") rules were 46.9% of rules and prescriptive ("do") rules 39.4%; most communities with rules mix both. Harassment, hate speech, spam, doxxing and trolling rules skew restrictive; format and "personality" (e.g. "be civil") rules skew prescriptive. — [Fiesler et al.](https://cmci.colorado.edu/idlab/assets/bibliography/pdf/Fiesler2018.pdf)
- Only 21% of rules mentioned consequences. — [Fiesler et al.](https://cmci.colorado.edu/idlab/assets/bibliography/pdf/Fiesler2018.pdf)
- Rules are mostly context-specific: only 3% of hand-coded rules appeared verbatim on more than one subreddit. — [Fiesler et al.](https://cmci.colorado.edu/idlab/assets/bibliography/pdf/Fiesler2018.pdf)

Rules and perceived governance (Leibmann et al. 2025, 5,225 subreddits, 67,545 unique rules, observational)
- 95% of communities declare between 2 and 14 rules (median 7). Communities with under 10 daily posts and comments average 4.32; huge ones average 9.26. This describes practice, not an optimum. — [Leibmann et al.](https://arxiv.org/pdf/2501.14163)
- Restrictive phrasing is more common (87% of communities have at least one restrictive rule, 70% at least one prescriptive). Prescriptive rules are associated with more positive perceptions of governance and restrictive rules with more negative ones, after adjusting only for community size and topic. — [Leibmann et al.](https://arxiv.org/pdf/2501.14163)
- Rules about peer engagement, post format, tags and commercialization are associated with better perceptions; rules mentioning bans and brigading with worse ones. — [Leibmann et al.](https://arxiv.org/pdf/2501.14163)
- Adding a rule is followed by a small improvement (+0.61 points positive, -0.77 negative sentiment in governance discussion) that fades after about six months. — [Leibmann et al.](https://arxiv.org/pdf/2501.14163)
- Authors' stated limits: likely unadjusted confounders; enforcement and visibility of rules not measured. — [Leibmann et al.](https://arxiv.org/pdf/2501.14163)

Explanations at enforcement time
- A study of 32 million Reddit posts found removal explanations were associated with lower odds of a user's future removals (observed association; seen here only as a search summary, full text not opened). — [Jhaver et al. summary](https://medium.com/acm-cscw/does-transparency-in-moderation-really-matter-b86bab9b4810)

Prohibition signs and norm salience (offline, not online communities)
- Field experiments found that a prohibition sign placed where there are visible traces of violation (graffiti, litter) can increase violations of that norm and others. — [Keizer, Lindenberg & Steg 2011](https://www.rug.nl/staff/e.m.steg/keizerlindenbergstegprohibition.pdf)
- In Cialdini's petrified-wood study, a message describing widespread theft led to more theft than an injunctive "don't" message, which suppressed it (search summary only). — [Griskevicius/Cialdini social norms paper](https://www3.uwsp.edu:443/cnr-ap/UWEXLakes/Documents/ecology/shoreland/marketing/social_norms_griskevicius.pdf)

AI moderator reading community rules
- GPT-3.5 moderating 95 subreddits by their rules: median accuracy 64%, precision 83%, recall about 40%. — [Kumar et al., "Watch Your Language"](https://arxiv.org/pdf/2309.14517)
- The model invoked restrictive rules more readily (87% of those rules were used) than prescriptive (77%) or format rules (71%). The authors suggest LLM enforcement might need restrictive framings. False-positive error rates barely differed by rule type (18.5% restrictive, 15.9% prescriptive). — [Kumar et al.](https://arxiv.org/pdf/2309.14517)
- Most model errors came from missing context (conversation, post, or world knowledge). — [Kumar et al.](https://arxiv.org/pdf/2309.14517)
- A later Reddit case study estimated 15.2% of removals were incorrect, mainly from citing the wrong rule, and reports that a tool that clarifies ambiguous rules improved identification of the violated rule by 38.0% (search summary only, full text not opened). — [ACM study](https://dl.acm.org/doi/10.1145/3774904.3792999)

### Inferences
- There is a tension for a dual audience: "do this" phrasing correlates with better member sentiment, while an older LLM acted more on "don't" phrasing. A combined form (positive norm first, then the concrete prohibited behavior, then an example) would plausibly serve both; no study found tests this.
- The GPT-3.5 results are from an old model; the size of the effect likely differs for current models. Testing rule wording against the bot's own model would be more informative.
- "Less used" is not the same as "worse": a prescriptive rule may describe an aspiration the model rightly does not punish. This suggests marking aspirational text as guidance and keeping enforceable rules explicit, so the AI does not have to guess which is which.
- Since the Matias effect was shown for rules displayed where people post, channel-level guidelines (topic, pinned message) are a reasonable place to surface the few norms that matter there.
- A rule list naming rampant bad behavior ("people keep spamming, stop") may normalize it; state the expected behavior instead.

### Gaps
- No randomized study found comparing positive with prohibitive wording of the same rule.
- No study found testing the effect of rule count or rule length on compliance.
- No Discord-specific quantitative study of rules or channel guidelines turned up in these searches (which were not exhaustive on Discord research).
- Kraut & Resnick, "Building Successful Online Communities" (design claims on norms): chapter text not retrieved, so no claims are quoted from it. — [CMU record](https://kilthub.cmu.edu/articles/journal_contribution/Regulating_Behavior_in_Online_Communities/6470384)

## What do experienced moderators recommend for rule wording and for default channel etiquette?

### Takeaway
Official Discord guidance favors short, plain rules that are specific enough to follow but not exhaustive, with reasons given, and enforced by their spirit with moderator judgment. No platform-wide "default etiquette" for a channel without a topic was found; the closest well-established generic norms (Discourse's default guidelines) are stay on topic, don't derail, criticize ideas not people, don't spam.

### Cited Findings

Wording, length, specificity
- "Keep your language simple, clear, and direct." — [Discord, Keeping your community safe](https://discord.com/community/keeping-your-community-safe)
- "The further into the weeds you get, the more people can try to find ways to act around it". — [Discord](https://discord.com/community/keeping-your-community-safe)
- Rules should be "specific enough to ensure comprehension and compliance without being overly wordy", without listing every prohibited behavior; too many examples can suggest the list is complete, so unlisted behavior seems allowed. — [Discord Moderator Academy 401, Transparency](https://discord.com/moderation/360058646314-401-transparency-in-moderation)
- Write down even common-sense expectations so members have a clear expectation of how to behave. — [Discord, Developing server rules](https://discord.com/community/developing-server-rules)
- Neither of the two Discord rules pages opened gives a recommended number of rules. — [Developing server rules](https://discord.com/community/developing-server-rules), [Keeping your community safe](https://discord.com/community/keeping-your-community-safe)

Explaining why
- Sharing the reasoning behind a rule helps members see why it exists (the Academy's example: why calling someone a particular word is prohibited). — [Discord Moderator Academy 401](https://discord.com/moderation/360058646314-401-transparency-in-moderation)
- Over-publishing internal moderator guidelines gives "rules lawyers" material to use the letter of rules against their spirit. — [Discord Moderator Academy 401](https://discord.com/moderation/360058646314-401-transparency-in-moderation)

Avoiding over-strictness
- Moderators should judge by the spirit of the rules, not blindly follow the letter, and enforce "only when it makes sense". If a technically rule-breaking post leads to appropriate conversation, do not warn "because the rules say so"; revise the rule. — [Discord, Developing moderator guidelines](https://discord.com/safety/developing-moderator-guidelines)
- Be lenient with members who make occasional mistakes, and act faster on bad-faith users; treat rules as a living document. — [Discord, Developing moderator guidelines](https://discord.com/safety/developing-moderator-guidelines)
- Optional provisions (e.g. against name hoisting) can be dropped if the behavior does not bother the community. — [Discord, Developing server rules](https://discord.com/community/developing-server-rules)
- Enforce consistently; de-escalate and give second chances before escalating. — [Discord, Keeping your community safe](https://discord.com/community/keeping-your-community-safe)

Channel-specific rules and defaults
- "It is perfectly normal to set up channel-specific rules or to even override certain server rules in certain channels", e.g. a current-events channel for civil debate, or separate on-topic and off-topic channels. Other examples: a self-promotion channel for artists, an image spam channel. — [Discord, Developing server rules](https://discord.com/community/developing-server-rules)
- Discourse's default forum guidelines: "Don't divert a topic by changing it midstream"; start a new topic instead; "criticize ideas, not people"; improve the discussion "however small"; "Don't post spam or otherwise vandalize the forum"; "These are not hard and fast rules, merely aids to the human judgment of our community." — [Discourse FAQ](https://meta.discourse.org/faq?tl=en)
- Reddiquette, Reddit's community-written etiquette, leads with "Remember the human" and asks people to read a community's rules before posting. — [Archived Reddiquette](https://webarchive.library.unt.edu/web/20150114171445/http://www.reddit.com/wiki/reddiquette) (also described in [Fiesler et al.](https://cmci.colorado.edu/idlab/assets/bibliography/pdf/Fiesler2018.pdf))

### Inferences
- Suggested default for a channel with no topic (synthesis, not a sourced standard): general conversation is welcome; follow the server rules; be considerate and argue with ideas, not people; don't flood or spam; don't derail an active conversation; if a subject has its own channel, prefer it; these are guidance, not grounds for punishment on their own.
- The absence of a topic should not make an AI moderator treat anything as "off-topic". With no stated subject there is nothing to be off-topic from, so only server rules should be enforceable there.
- For rules read by an AI: state what is not allowed concretely, say that examples are non-exhaustive ("for example"), include the purpose of each rule so intent can guide edge cases, and list what is explicitly fine (banter, swearing, disagreement) to limit false positives. The last point is a design judgment; no source found measured it.
- "Spirit of the rules" judgment is something a human has context for; an AI moderator mostly lacks it (see missing-context errors above), so default channel etiquette should probably lead to the lightest response or none.

### Gaps
- No official Discord default for channels without a topic was found; third-party templates surfaced in search were of low quality and are not relied on.
- Experienced community-management books and essays (e.g. on rule count such as "keep it to 5-10 rules") were not retrieved, so no rule-count recommendation from experts is reported.
