# Write short rules that people recognise

The best default for a general-purpose server is **about a dozen short rules, each naming a concrete behaviour, plus channel etiquette that never becomes grounds for punishment on its own**. Large communities share a narrow core: respect, no harassment or hate, no spam or unapproved ads, nothing explicit, privacy, and the right topic in the right place. Discord's own advice is to keep wording "simple, clear, and direct" and to stress the spirit over fine print ([Discord](https://discord.com/community/keeping-your-community-safe)). The AI audience adds one requirement: say what is not allowed, and also what is fine, so the model does not have to guess. Modcord's current default has five one-line rules and a three-word channel guideline, so there is room to grow without writing a legal code. The proposed texts appear below. No study reviewed here tests how long a rule list should be, so the length is a judgement drawn from practice.

## Thirteen communities agree on a small core

Published rules range from two headlines to about ten, with detail pushed into sub-bullets or a separate code of conduct. PaperMC boils its set down to "Don't be a jerk / Listen to project staff" ([PaperMC](https://papermc.io/community/guidelines)), while Python Discord lists ten one-line rules ([Python Discord](https://www.pythondiscord.com/pages/rules/)). Reddit shows a similar scale: **95% of communities with rules declare between 2 and 14, with a median of 7** ([Leibmann et al.](https://arxiv.org/pdf/2501.14163)). That describes habit, not an optimum.

The table counts explicit mentions across 13 communities: [Python Discord](https://www.pythondiscord.com/pages/rules/) (with its [code of conduct](https://www.pythondiscord.com/pages/code-of-conduct/)), [Reactiflux](https://www.reactiflux.com/guidelines), [The Programmer's Hangout](https://theprogrammershangout.com/rules/), [The Odin Project](https://raw.githubusercontent.com/TheOdinProject/top-meta/main/community-rules.md), [PaperMC](https://papermc.io/community/guidelines), [Rust](https://www.rust-lang.org/policies/code-of-conduct), [Godot](https://godotengine.org/code-of-conduct/), [Hack Club](https://hackclub.com/conduct/), [Recurse Center](https://www.recurse.com/social-rules), [Stardew Valley forums](https://forums.stardewvalley.net/pages/rules/), [Warframe chat](https://www.warframe.com/en/chatrules), [Project Pokémon](https://projectpokemon.org/home/discord/rules/) and an older [unofficial Roblox DevForum server](https://devforum.roblox.com/t/rules-of-the-unofficial-roblox-devforum-community/298408) (read only in part). Not all are Discord servers, and the sample leans toward tech, so treat the counts as indicative.

| Theme | Communities (of 13) | In the proposed default? |
|---|---|---|
| No hate, discrimination or harassment | 12 | Yes |
| Be kind and respectful | 11 | Yes |
| No spam; no unapproved ads; nothing explicit | 9 each | Yes |
| Stay on topic; name and avatar rules; privacy | 7 each | Yes |
| Avoid politics and controversy; no piracy or illegal content | 6 each | Piracy yes, politics no |
| Don't argue moderation in public | 5 | Softened to "take it to staff" |
| English only | 3 | No |

Leaving out a politics ban is deliberate. It is a choice about a community's character, and some communities handle it differently: Reactiflux allows such talk if it stays professional, and Discord's guide gives a civil current-events channel as an example of a channel-level rule ([Discord Moderator Academy](https://discord.com/moderation/1500000176081-203:-Developing-Server-Rules)). Homework, paid-work and AI-answer rules belong to help servers, not a general template.

Discord sets the floor. Its [Community Guidelines](https://discord.com/guidelines), effective September 2025, already bind every member and cover harassment including ban evasion, threats, doxxing, hate, sexual content, self-harm promotion, gore, spam, scams, impersonation and piracy. The [Terms](https://discord.com/terms) require members to be at least 13 and to meet their country's minimum age. Discord still recommends writing such basics into server rules so expectations are clear ([Discord](https://discord.com/moderation/1500000176081-203:-Developing-Server-Rules)). Two points shape the wording. Adult sexual content must sit in age-restricted channels ([Guidelines](https://discord.com/guidelines)). Supportive talk about self-harm is allowed, while promoting it or sharing methods is not ([Discord explainer](https://discord.com/safety/suicide-self-harm-policy-explainer)), so a blanket ban on the subject would punish people asking for help.

## Clear wording serves members and the model

The strongest evidence concerns visibility, not phrasing. In a randomized experiment on r/science, **pinning the rules in discussions raised newcomers' compliance by 8.4 percentage points** from a 52.5% reference baseline, and raised newcomer participation by about 70% ([Matias](https://pmc.ncbi.nlm.nih.gov/articles/PMC6525516)). It was one community, but it argues for putting rules where people read them.

On phrasing, the two audiences pull apart slightly. Across Reddit, "do this" rules are associated with better attitudes toward moderators and "don't" rules with worse ones, an observational link that does not show cause ([Leibmann et al.](https://arxiv.org/pdf/2501.14163)). A study of GPT-3.5 as moderator found it invoked 87% of restrictive rules but only 77% of prescriptive ones, with median accuracy of 64% and recall near 40% ([Kumar et al.](https://arxiv.org/pdf/2309.14517)). That model is old and current ones will score differently. Its main failure still matters: **most errors came from missing context**. A practical compromise, untested as far as this research found, is to open each rule with the positive norm or a plain headline, then name the prohibited behaviour with a few examples.

Examples need a warning label. Discord's moderator training advises rules specific enough to follow without being wordy, because long lists suggest that anything unlisted is allowed. It also recommends giving reasons, and cautions that publishing internal enforcement detail arms rules lawyers ([Discord Moderator Academy](https://discord.com/moderation/360058646314-401-transparency-in-moderation)). The proposed rules therefore say that examples are not complete and carry no strike counts or durations. Modcord's escalation ladder already lives in the system prompt, where it belongs.

## The proposed server rules

This draft keeps the current five rules' substance and aligns with what the system prompt already treats as fine, such as untargeted swearing, mutual banter, criticism of staff and people in distress. It can serve as `resources/server_rules.md` and can also be posted for members. At more than 2,000 characters, it needs two messages in a Discord channel.

```markdown
These are the default server rules. They are applied with a light touch: the spirit matters more than the exact wording, and examples are not complete lists.

1. **Be respectful.** Be respectful to other people and the server. Disagree with ideas, not people. Banter and swearing are fine when they are not meant to hurt; stop when someone asks or is no longer joking back.
2. **No harassment or threats.** No bullying, piling on, unwanted sexual remarks or repeated unwanted contact, including DMs. Never threaten anyone or tell them to hurt themselves.
3. **No hate speech or discrimination.** No slurs, hate symbols or attacks on people for who they are, such as their race, religion, disability, gender or sexual orientation. Asking about or reporting something offensive is fine.
4. **Keep it safe for all ages** unless a channel's guidelines clearly allow more. No sexual, gory or shock content. Adult content belongs only in age-restricted channels that allow it. Nothing sexual involving minors, anywhere, ever.
5. **Take care around self-harm.** It is fine to talk about how you feel and to ask for support. Do not encourage, glorify or share methods of suicide, self-harm or eating disorders.
6. **Protect privacy.** Do not share, or threaten to share, anyone's address, phone number, real name, photos or private messages without their consent.
7. **Don't spam.** No message floods, mass pings, or posting the same thing over and over or across channels.
8. **Ask before advertising.** Get staff approval for server invites, self-promotion, referral links, and buying or selling.
9. **No scams or illegal activity.** No phishing, malware, fake giveaways, account trading, piracy, cheats or illegal sales.
10. **Be honest about who you are.** Nicknames are fine; impersonating people or staff is not. Keep names and avatars clean. Do not use other accounts to get around a mute or ban, or try to trick the moderator bot.
11. **Use the right channel.** Follow each channel's topic and mark spoilers. An occasional tangent is fine.
12. **Follow Discord's rules.** The Terms of Service and Community Guidelines apply here, including the minimum age (at least 13, higher in some countries).

**If something is wrong,** tell a staff member instead of retaliating. You may question a moderation decision politely; where appeals are enabled, use `/appeal submit`.
```

## Default channel guidelines should guide, not punish

No official Discord default for a channel without a topic turned up. The closest generic norms are Discourse's: don't divert a topic midstream, criticize ideas rather than people, don't spam, and treat all of it as "aids to the human judgment of our community" ([Discourse](https://meta.discourse.org/faq?tl=en)). Discord, for its part, says channel-specific rules and overrides are "perfectly normal" ([Discord Moderator Academy](https://discord.com/moderation/1500000176081-203:-Developing-Server-Rules)). A default must therefore grant no permissions and invent no topic. The proposed replacement for `No specific guidelines.` fits within a 1,024-character channel topic.

```markdown
This channel has no guidelines of its own, so only the server rules are enforced here. General conversation is welcome, and no subject is off-topic. Good habits: be considerate, give a conversation room before changing the subject, use a more fitting channel if there is one, mark spoilers, and don't flood the chat. These habits are friendly suggestions and are never a reason for moderation on their own. Nothing here allows what the server rules forbid.
```

Server owners who write their own topics get the best results by stating the purpose first, then what is welcome, then any exception to the server rules, for example: "Art sharing and friendly critique. Self-promotion of your own art is welcome here."

## What the code means for adopting this

Four behaviours of the bot affect these texts. A server's rules channel **replaces** the default rules entirely (`src/moderation/pipeline.rs`), so a server with thin rules keeps only the system prompt's "Always act on" list as backstop. The model receives each channel's name and guidelines but not Discord's age-restricted flag (`src/moderation/collect.rs`), so an adult channel has to say what it allows in its topic. This matters more now that only age-verified adults can open such channels ([Discord](https://discord.com/safety/how-discord-is-building-safer-experiences-for-teens), [policy update](https://discord.com/safety/important-policy-updates)). Topics are synced only for ordinary text channels (`src/tasks.rs`), so threads and other channel types get the default guideline even when their parent has a topic. Finally, the default guideline goes with every undescribed channel in a batch, which adds a little to each request.

Shipping the change takes more than editing the two resource files. A unit test in `src/config.rs` expects the guideline to equal `No specific guidelines.` exactly, and expects the rules to contain "Be respectful", which the draft keeps. Existing installs never overwrite their `config/` files, so the production copies need updating by hand after a backup. The drafts have not been run against a model. Before release, replay ordinary banter, a venting message, a tangent in an undescribed channel and a few clear violations through the configured model and compare the decisions with the old text.

## Conclusion

A longer default is worth having only if the added words remove guesswork. The useful additions are boundaries that both a newcomer and a model can check: what counts as spam, what may be said about self-harm, when banter stops being banter, and what an untitled channel permits. Enforcement numbers, strike systems and niche etiquette would lengthen the text without doing that.

The open question is measurement. Nothing reviewed here shows that one wording or rule count beats another for a current AI moderator. The bot's appeals and reversed actions are a ready signal: if reversals cluster around one rule after the change, rewrite that rule, which matches Discord's advice to treat rules as a living document ([Discord](https://discord.com/safety/developing-moderator-guidelines)).
