//! What the rules of a firewall come to. Nothing here asks Windows, and the same
//! reckoning says what is told to the user, what has to be done and whether it did.

use super::{NotAllowed, Wall};
use crate::reach::{PortKey, Proto};

/// What of the firewall counts for a server.
pub(super) struct Policy {
    /// The kinds of network that are on now.
    pub(super) profiles: Vec<Profile>,
    pub(super) changes: Changes,
    /// There are rules of a company, which may not be in `rules`.
    pub(super) company_rules: bool,
    /// The rules for what comes in that are on, and those of this `java.exe` that
    /// are off.
    pub(super) rules: Vec<Rule>,
}

impl Policy {
    /// The kinds of network that are on now and have the firewall on.
    pub(super) fn guarded(&self) -> i32 {
        let on = self.profiles.iter().filter(|profile| profile.on);
        on.fold(0, |all, profile| all | profile.bit)
    }

    /// The ports that the app's own rules let in, each once.
    pub(super) fn ours(&self) -> Vec<PortKey> {
        let mut ours = Vec::new();
        for port in self.rules.iter().filter_map(Rule::own_port) {
            if !ours.contains(&port) {
                ours.push(port);
            }
        }
        ours
    }
}

#[derive(Clone, Copy)]
pub(super) struct Profile {
    pub(super) bit: i32,
    pub(super) on: bool,
    /// Lets nobody in, whatever the rules say.
    pub(super) blocks_all: bool,
    /// Lets everybody in whom no rule blocks.
    pub(super) lets_by_default: bool,
}

/// Whether rules that are put in count.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Changes {
    Count,
    AllBlocked,
    Managed,
}

#[derive(Clone)]
pub(super) struct Rule {
    /// One that is off does nothing.
    pub(super) on: bool,
    /// Whether the app put it in, as its name says.
    pub(super) ours: bool,
    pub(super) app: App,
    pub(super) blocks: bool,
    /// `None` for both.
    pub(super) proto: Option<Proto>,
    pub(super) ports: Ports,
    pub(super) profiles: i32,
    pub(super) scope: Scope,
}

/// Which program a rule is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum App {
    Any,
    This,
    /// Maybe this one, by another spelling of its path.
    Unsure,
    Other,
}

/// For whom a rule holds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Everyone,
    /// Only some addresses, network cards or users.
    Some,
    /// A service of Windows or an app of its store, which a server is not.
    NoServer,
}

#[derive(Clone)]
pub(super) struct Ports {
    /// First and last of each range.
    pub(super) ranges: Vec<(u16, u16)>,
    /// There is also something by name, such as `RPC`, or something unknown.
    pub(super) more: bool,
}

/// Whether a rule holds for a port.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    No,
    Maybe,
    Yes,
}

/// The local ports of a rule as Windows writes them: `25565,30000-30010`.
pub(super) fn ports_of(text: &str) -> Ports {
    let mut ports = Ports {
        ranges: Vec::new(),
        more: false,
    };
    if text.trim().is_empty() {
        ports.ranges.push((0, u16::MAX));
    }
    let parts = text.split(',').map(str::trim);
    for part in parts.filter(|part| !part.is_empty()) {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        match (first.trim().parse(), last.trim().parse()) {
            _ if part == "*" => ports.ranges.push((0, u16::MAX)),
            (Ok(first), Ok(last)) => ports.ranges.push((first, last)),
            _ => ports.more = true,
        }
    }
    ports
}

impl Rule {
    /// Leaves out which program it is for.
    fn hits(&self, port: PortKey, profile: i32) -> Hit {
        let within = |(first, last): &(u16, u16)| (*first..=*last).contains(&port.number);
        let of_proto = self.proto.is_none_or(|proto| proto == port.proto);
        if !self.on || self.profiles & profile == 0 || !of_proto || self.scope == Scope::NoServer {
            return Hit::No;
        }
        match (self.ports.ranges.iter().any(within), self.scope) {
            (true, Scope::Everyone) => Hit::Yes,
            (true, _) => Hit::Maybe,
            (false, _) if self.ports.more => Hit::Maybe,
            (false, _) => Hit::No,
        }
    }

    /// The port it lets in, if it is on and just as the app puts one in, on whatever
    /// kinds of network: nobody else's rule, and none that lets in more.
    pub(super) fn own_port(&self) -> Option<PortKey> {
        let [(first, last)] = self.ports.ranges[..] else {
            return None;
        };
        let own = self.on
            && self.ours
            && !self.blocks
            && self.app == App::This
            && first == last
            && !self.ports.more
            && self.scope == Scope::Everyone;
        self.proto.filter(|_| own).map(|proto| PortKey {
            number: first,
            proto,
        })
    }

    /// Whether it is one of ours that is off and just what would be put in for this
    /// port: an interrupted run left it, or the user switched it off. One that lets
    /// in more is not switched on for it, nor one of somebody else.
    fn is_off_for(&self, port: PortKey, profiles: i32) -> bool {
        !self.on
            && self.ours
            && !self.blocks
            && self.app == App::This
            && self.proto == Some(port.proto)
            && self.ports.ranges == [(port.number, port.number)]
            && !self.ports.more
            && self.profiles == profiles
            && self.scope == Scope::Everyone
    }

    /// Whether it surely lets this `java.exe` be reached there by everyone.
    fn lets_in(&self, port: PortKey, profile: i32) -> bool {
        !self.blocks
            && matches!(self.app, App::Any | App::This)
            && self.hits(port, profile) == Hit::Yes
    }
}

/// What the rules come to for these ports. The worst of all ports and kinds of
/// network counts, and what cannot be told is never open.
pub(super) fn reckon(policy: &Policy, ports: &[PortKey]) -> Wall {
    if policy.profiles.is_empty() || policy.changes == Changes::Managed {
        return Wall::Unknown;
    }
    let mut worst = Wall::Open;
    for profile in policy.profiles.iter().filter(|profile| profile.on) {
        for port in ports {
            let here = reckon_one(policy, *profile, *port);
            let rank = |wall| match wall {
                Wall::Open => 0,
                Wall::Unknown => 1,
                Wall::Blocked { by_rule } => 2 + i32::from(by_rule),
            };
            if rank(here) > rank(worst) {
                worst = here;
            }
        }
    }
    worst
}

fn reckon_one(policy: &Policy, profile: Profile, port: PortKey) -> Wall {
    if profile.blocks_all || policy.changes == Changes::AllBlocked {
        return Wall::Blocked { by_rule: false };
    }
    // What blocks goes before what lets in.
    let mut blocked = false;
    let mut unsure = policy.company_rules;
    for rule in policy.rules.iter().filter(|rule| rule.blocks) {
        match (rule.hits(port, profile.bit), rule.app) {
            (Hit::No, _) | (_, App::Other) => {}
            (Hit::Yes, App::This) => return Wall::Blocked { by_rule: true },
            (Hit::Yes, App::Any) => blocked = true,
            (Hit::Maybe, _) | (Hit::Yes, App::Unsure) => unsure = true,
        }
    }
    if blocked {
        return Wall::Blocked { by_rule: false };
    }
    if unsure {
        return Wall::Unknown;
    }
    let mut rules = policy.rules.iter();
    if profile.lets_by_default || rules.any(|rule| rule.lets_in(port, profile.bit)) {
        return Wall::Open;
    }
    let maybe = policy.rules.iter().any(|rule| {
        !rule.blocks && rule.app == App::Unsure && rule.hits(port, profile.bit) == Hit::Yes
    });
    if maybe {
        Wall::Unknown
    } else {
        Wall::Blocked { by_rule: false }
    }
}

/// What has to be done for the ports to be let in.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Steps {
    pub(super) add: Vec<PortKey>,
    /// Which of the rules are to be switched on, instead of putting in the same.
    pub(super) on: Vec<usize>,
    /// Which are to be switched off.
    pub(super) off: Vec<usize>,
}

impl Steps {
    pub(super) fn is_empty(&self) -> bool {
        self.add.is_empty() && self.on.is_empty() && self.off.is_empty()
    }
}

/// Only rules for exactly this `java.exe` that surely block one of the ports now
/// are ever among those to be switched off. Once all steps are done, [`reckon`] says `Open`:
/// where it could not, that is an error here already.
pub(super) fn plan(
    policy: &Policy,
    ports: &[PortKey],
    over_block: bool,
) -> Result<Steps, NotAllowed> {
    let guarded = || policy.profiles.iter().filter(|profile| profile.on);
    if policy.changes == Changes::Managed || policy.company_rules {
        return Err(NotAllowed::Managed);
    }
    if policy.profiles.is_empty() {
        return Err(NotAllowed::Failed);
    }
    let all_blocked = policy.changes == Changes::AllBlocked;
    if guarded().any(|profile| profile.blocks_all || all_blocked) {
        return Err(NotAllowed::AllBlocked);
    }
    let mut off = Vec::new();
    for (at, rule) in policy.rules.iter().enumerate() {
        let hits = guarded().flat_map(|profile| {
            let hits = ports.iter().map(|port| rule.hits(*port, profile.bit));
            hits.filter(|hit| *hit != Hit::No)
        });
        let hits: Vec<Hit> = hits.collect();
        if !rule.blocks || rule.app == App::Other || hits.is_empty() {
            continue;
        }
        if rule.app != App::This || hits.contains(&Hit::Maybe) {
            return Err(NotAllowed::OtherRule);
        }
        off.push(at);
    }
    if !off.is_empty() && !over_block {
        return Err(NotAllowed::ThisJava);
    }
    let (mut add, mut on) = (Vec::new(), Vec::new());
    for port in ports {
        let open = guarded().all(|profile| {
            let mut rules = policy.rules.iter();
            profile.lets_by_default || rules.any(|rule| rule.lets_in(*port, profile.bit))
        });
        if open {
            continue;
        }
        let mut rules = policy.rules.iter();
        match rules.position(|rule| rule.is_off_for(*port, policy.guarded())) {
            Some(at) => on.push(at),
            None => add.push(*port),
        }
    }
    Ok(Steps { add, on, off })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const PRIVATE: i32 = 2;
    const PUBLIC: i32 = 4;
    const EVERY: i32 = i32::MAX;

    pub(in crate::reach::firewall) const GAME: PortKey = tcp(25565);
    pub(in crate::reach::firewall) const VOICE: PortKey = PortKey {
        number: 24454,
        proto: Proto::Udp,
    };

    const fn tcp(number: u16) -> PortKey {
        PortKey {
            number,
            proto: Proto::Tcp,
        }
    }

    fn profile(bit: i32) -> Profile {
        Profile {
            bit,
            on: true,
            blocks_all: false,
            lets_by_default: false,
        }
    }

    pub(in crate::reach::firewall) fn policy(rules: Vec<Rule>) -> Policy {
        Policy {
            profiles: vec![profile(PRIVATE)],
            changes: Changes::Count,
            company_rules: false,
            rules,
        }
    }

    pub(in crate::reach::firewall) fn rule(
        blocks: bool,
        app: App,
        proto: Option<Proto>,
        ports: &str,
    ) -> Rule {
        Rule {
            on: true,
            ours: true,
            app,
            blocks,
            proto,
            ports: ports_of(ports),
            profiles: EVERY,
            scope: Scope::Everyone,
        }
    }

    pub(in crate::reach::firewall) fn lets(app: App, ports: &str) -> Rule {
        rule(false, app, Some(Proto::Tcp), ports)
    }

    pub(in crate::reach::firewall) fn blocks(app: App, ports: &str) -> Rule {
        rule(true, app, Some(Proto::Tcp), ports)
    }

    pub(in crate::reach::firewall) fn on(rule: Rule, profiles: i32) -> Rule {
        Rule { profiles, ..rule }
    }

    fn within(rule: Rule, scope: Scope) -> Rule {
        Rule { scope, ..rule }
    }

    #[test]
    fn only_a_rule_just_as_the_app_makes_it_counts_as_its_own() {
        let own = || lets(App::This, "25565");
        assert_eq!(own().own_port(), Some(GAME));
        assert_eq!(on(own(), PUBLIC).own_port(), Some(GAME));
        for other in [
            Rule { on: false, ..own() },
            Rule {
                ours: false,
                ..own()
            },
            Rule {
                proto: None,
                ..own()
            },
            within(own(), Scope::Some),
            blocks(App::This, "25565"),
            lets(App::Any, "25565"),
            lets(App::Unsure, "25565"),
            lets(App::Other, "25565"),
            lets(App::This, "25565-25566"),
            lets(App::This, "25565,25566"),
            lets(App::This, "25565,RPC"),
            lets(App::This, "*"),
        ] {
            assert_eq!(other.own_port(), None);
        }
        let twice = policy(vec![own(), on(own(), PUBLIC), blocks(App::This, "*")]);
        assert_eq!(twice.ours(), [GAME]);
    }

    const SHUT: Wall = Wall::Blocked { by_rule: false };
    const SHUT_BY_RULE: Wall = Wall::Blocked { by_rule: true };

    #[test]
    fn the_rules_decide_whether_the_game_is_let_in() {
        use App::{Any, Other, This, Unsure};
        let cases = [
            ("no rule", vec![], SHUT),
            ("this Java", vec![lets(This, "*")], Wall::Open),
            (
                "this Java, no ports named",
                vec![lets(This, "")],
                Wall::Open,
            ),
            ("this port", vec![lets(This, "25565")], Wall::Open),
            ("another port", vec![lets(This, "25566")], SHUT),
            ("a list", vec![lets(Any, "80,25565, 90")], Wall::Open),
            ("a range", vec![lets(Any, "25000-26000")], Wall::Open),
            (
                "the ends of ranges",
                vec![lets(Any, "1-25564,25566-65535")],
                SHUT,
            ),
            ("a port by name", vec![lets(Any, "RPC")], SHUT),
            ("another program", vec![lets(Other, "*")], SHUT),
            ("maybe this Java", vec![lets(Unsure, "*")], Wall::Unknown),
            (
                "both protocols",
                vec![rule(false, This, None, "")],
                Wall::Open,
            ),
            (
                "UDP only",
                vec![rule(false, This, Some(Proto::Udp), "*")],
                SHUT,
            ),
            (
                "on another network",
                vec![on(lets(This, "*"), PUBLIC)],
                SHUT,
            ),
            (
                "only from home",
                vec![within(lets(This, "*"), Scope::Some)],
                SHUT,
            ),
            (
                "for a service",
                vec![within(lets(Any, "*"), Scope::NoServer)],
                SHUT,
            ),
            // What blocks goes first, in whatever order they come.
            (
                "blocked Java",
                vec![lets(This, "*"), blocks(This, "*")],
                SHUT_BY_RULE,
            ),
            (
                "blocked Java first",
                vec![blocks(This, "*"), lets(This, "*")],
                SHUT_BY_RULE,
            ),
            (
                "blocked port",
                vec![lets(This, "*"), blocks(Any, "25565")],
                SHUT,
            ),
            (
                "blocked twice",
                vec![blocks(Any, "25565"), blocks(This, "*")],
                SHUT_BY_RULE,
            ),
            (
                "another port blocked",
                vec![lets(This, "*"), blocks(This, "80")],
                Wall::Open,
            ),
            (
                "another program blocked",
                vec![lets(This, "*"), blocks(Other, "*")],
                Wall::Open,
            ),
            (
                "blocked on another network",
                vec![lets(This, "*"), on(blocks(This, "*"), PUBLIC)],
                Wall::Open,
            ),
            (
                "maybe blocked",
                vec![lets(This, "*"), blocks(Unsure, "*")],
                Wall::Unknown,
            ),
            (
                "a named port blocked",
                vec![lets(This, "*"), blocks(Any, "RPC")],
                Wall::Unknown,
            ),
            (
                "someone blocked",
                vec![lets(This, "*"), within(blocks(Any, "*"), Scope::Some)],
                Wall::Unknown,
            ),
            (
                "a service blocked",
                vec![lets(This, "*"), within(blocks(Any, "*"), Scope::NoServer)],
                Wall::Open,
            ),
        ];
        for (name, rules, wall) in cases {
            assert_eq!(reckon(&policy(rules), &[GAME]), wall, "{name}");
        }
    }

    #[test]
    fn the_worst_of_all_ports_and_networks_counts() {
        let both = || {
            vec![
                lets(App::This, "25565"),
                rule(false, App::This, Some(Proto::Udp), "24454"),
            ]
        };
        assert_eq!(reckon(&policy(both()), &[GAME, VOICE]), Wall::Open);
        assert_eq!(reckon(&policy(both()), &[GAME, VOICE, tcp(8100)]), SHUT);

        let two = |rules| Policy {
            profiles: vec![profile(PRIVATE), profile(PUBLIC)],
            ..policy(rules)
        };
        assert_eq!(reckon(&two(both()), &[GAME]), Wall::Open);
        let at_home = vec![on(lets(App::This, "*"), PRIVATE)];
        assert_eq!(reckon(&two(at_home), &[GAME]), SHUT);
    }

    #[test]
    fn what_the_firewall_is_set_to_goes_before_its_rules() {
        let with = |change: fn(&mut Policy)| {
            let mut policy = policy(vec![lets(App::This, "*")]);
            change(&mut policy);
            reckon(&policy, &[GAME])
        };
        assert_eq!(with(|_| {}), Wall::Open);
        assert_eq!(with(|policy| policy.profiles[0].blocks_all = true), SHUT);
        assert_eq!(with(|policy| policy.changes = Changes::AllBlocked), SHUT);
        assert_eq!(
            with(|policy| policy.changes = Changes::Managed),
            Wall::Unknown
        );
        assert_eq!(with(|policy| policy.company_rules = true), Wall::Unknown);
        assert_eq!(with(|policy| policy.profiles.clear()), Wall::Unknown);
        let off = |policy: &mut Policy| {
            policy.profiles[0].on = false;
            policy.rules = vec![blocks(App::This, "*")];
        };
        assert_eq!(with(off), Wall::Open);
        let lets_all = |policy: &mut Policy| {
            policy.profiles[0].lets_by_default = true;
            policy.rules.clear();
        };
        assert_eq!(with(lets_all), Wall::Open);
    }

    fn steps(add: &[PortKey], off: &[usize]) -> Result<Steps, NotAllowed> {
        Ok(Steps {
            add: add.to_vec(),
            on: Vec::new(),
            off: off.to_vec(),
        })
    }

    #[test]
    fn a_rule_is_only_put_in_where_none_lets_in_yet() {
        let ports = [GAME, VOICE];
        assert_eq!(plan(&policy(vec![]), &ports, false), steps(&ports, &[]));
        let some = policy(vec![lets(App::This, "25565")]);
        assert_eq!(plan(&some, &ports, false), steps(&[VOICE], &[]));
        let all = policy(vec![rule(false, App::This, None, "")]);
        assert_eq!(plan(&all, &ports, false), steps(&[], &[]));
        let default = Policy {
            profiles: vec![Profile {
                lets_by_default: true,
                ..profile(PRIVATE)
            }],
            ..policy(vec![blocks(App::This, "*")])
        };
        assert_eq!(plan(&default, &ports, true), steps(&[], &[0]));
        // One that may be for this Java does not do, nor one for the PC's other
        // network.
        let maybe = policy(vec![lets(App::Unsure, "*")]);
        assert_eq!(plan(&maybe, &[GAME], false), steps(&[GAME], &[]));
        let elsewhere = policy(vec![on(lets(App::This, "*"), PUBLIC)]);
        assert_eq!(plan(&elsewhere, &[GAME], false), steps(&[GAME], &[]));
    }

    #[test]
    fn only_what_blocks_this_java_goes_and_only_if_that_was_asked_for() {
        let rules = || {
            policy(vec![
                blocks(App::Other, "*"),
                blocks(App::This, "*"),
                blocks(App::Any, "80"),
                lets(App::This, "*"),
                // Neither is in the way of the game.
                blocks(App::This, "80"),
                on(blocks(App::This, "*"), PUBLIC),
                within(blocks(App::This, "*"), Scope::NoServer),
            ])
        };
        assert_eq!(plan(&rules(), &[GAME], true), steps(&[], &[1]));
        assert_eq!(plan(&rules(), &[GAME], false), Err(NotAllowed::ThisJava));
    }

    #[test]
    fn nothing_is_done_where_it_would_not_help() {
        let foreign = policy(vec![blocks(App::This, "*"), blocks(App::Any, "25565")]);
        assert_eq!(plan(&foreign, &[GAME], true), Err(NotAllowed::OtherRule));
        let with = |change: fn(&mut Policy)| {
            let mut policy = policy(vec![]);
            change(&mut policy);
            plan(&policy, &[GAME], true)
        };
        let managed = with(|policy| policy.changes = Changes::Managed);
        assert_eq!(managed, Err(NotAllowed::Managed));
        let blocked = with(|policy| policy.changes = Changes::AllBlocked);
        assert_eq!(blocked, Err(NotAllowed::AllBlocked));
        let blocked = with(|policy| policy.profiles[0].blocks_all = true);
        assert_eq!(blocked, Err(NotAllowed::AllBlocked));
        let offline = with(|policy| policy.profiles.clear());
        assert_eq!(offline, Err(NotAllowed::Failed));
    }

    fn switched_off(rule: Rule) -> Rule {
        Rule { on: false, ..rule }
    }

    #[test]
    fn a_rule_that_is_off_does_nothing_and_is_switched_on_before_another_is_put_in() {
        let own = || switched_off(on(lets(App::This, "25565"), PRIVATE));
        let left = policy(vec![switched_off(blocks(App::This, "*")), own(), own()]);
        assert_eq!(reckon(&left, &[GAME]), SHUT);
        let on_again = Steps {
            add: vec![VOICE],
            on: vec![1],
            off: Vec::new(),
        };
        assert_eq!(plan(&left, &[GAME, VOICE], false), Ok(on_again));
        // None of these is what would be put in.
        for other in [
            lets(App::This, "*"),
            lets(App::This, "25565,80"),
            lets(App::This, "25565,RPC"),
            lets(App::Any, "25565"),
            blocks(App::This, "25565"),
            rule(false, App::This, None, "25565"),
            within(lets(App::This, "25565"), Scope::Some),
        ] {
            let policy = policy(vec![switched_off(on(other, PRIVATE))]);
            assert_eq!(plan(&policy, &[GAME], true), steps(&[GAME], &[]));
        }
        // Somebody else's is left as it is, also where ours comes after it.
        let foreign = || Rule {
            ours: false,
            ..own()
        };
        let alone = policy(vec![foreign()]);
        assert_eq!(plan(&alone, &[GAME], true), steps(&[GAME], &[]));
        let ours_on = Steps {
            add: Vec::new(),
            on: vec![1],
            off: Vec::new(),
        };
        let before_ours = policy(vec![foreign(), own()]);
        assert_eq!(plan(&before_ours, &[GAME], true), Ok(ours_on));
        let wider = policy(vec![switched_off(lets(App::This, "25565"))]);
        assert_eq!(plan(&wider, &[GAME], true), steps(&[GAME], &[]));
    }

    #[test]
    fn what_may_block_is_not_taken_for_done() {
        for rule in [
            within(blocks(App::Any, "*"), Scope::Some),
            within(blocks(App::This, "*"), Scope::Some),
            blocks(App::Any, "RPC"),
            blocks(App::Unsure, "*"),
        ] {
            let policy = policy(vec![lets(App::This, "*"), rule]);
            assert_eq!(reckon(&policy, &[GAME]), Wall::Unknown);
            assert_eq!(plan(&policy, &[GAME], true), Err(NotAllowed::OtherRule));
        }
        let company = Policy {
            company_rules: true,
            ..policy(vec![lets(App::This, "*")])
        };
        assert_eq!(plan(&company, &[GAME], true), Err(NotAllowed::Managed));
    }

    #[test]
    fn a_network_without_a_firewall_asks_for_nothing() {
        let off = Profile {
            on: false,
            blocks_all: true,
            ..profile(PUBLIC)
        };
        let with = |profiles, rules| Policy {
            profiles,
            ..policy(rules)
        };
        let blocked_there = || vec![on(blocks(App::This, "*"), PUBLIC)];
        let both = with(vec![profile(PRIVATE), off], blocked_there());
        assert_eq!(plan(&both, &[GAME], false), steps(&[GAME], &[]));
        assert_eq!(both.guarded(), PRIVATE);
        let none = with(vec![off], blocked_there());
        assert_eq!(plan(&none, &[GAME], false), steps(&[], &[]));
        assert_eq!(reckon(&none, &[GAME]), Wall::Open);
    }

    /// What `plan` holds to be enough is what `reckon` calls open.
    #[test]
    fn once_all_steps_are_done_friends_get_in() {
        let ports = [GAME, VOICE];
        let some = || {
            let mut some = Vec::new();
            for app in [App::Any, App::This, App::Unsure, App::Other] {
                for blocked in [false, true] {
                    for (proto, text) in [(None, ""), (Some(Proto::Tcp), "25565"), (None, "RPC")] {
                        some.push(rule(blocked, app, proto, text));
                    }
                }
            }
            for port in ports {
                let number = port.number.to_string();
                let own = rule(false, App::This, Some(port.proto), &number);
                some.push(on(own, PRIVATE));
            }
            let off = some.clone().into_iter().map(switched_off);
            some.extend(off.collect::<Vec<_>>());
            some
        };
        let mut open = 0;
        for one in some() {
            for other in some() {
                let mut policy = policy(vec![one.clone(), other]);
                let Ok(steps) = plan(&policy, &ports, true) else {
                    assert_ne!(reckon(&policy, &ports), Wall::Open);
                    continue;
                };
                assert_eq!(steps.is_empty(), reckon(&policy, &ports) == Wall::Open);
                for at in steps.off {
                    policy.rules[at].on = false;
                }
                for at in steps.on {
                    policy.rules[at].on = true;
                }
                for port in steps.add {
                    let number = port.number.to_string();
                    let added = rule(false, App::This, Some(port.proto), &number);
                    policy.rules.push(added);
                }
                assert_eq!(reckon(&policy, &ports), Wall::Open);
                open += 1;
            }
        }
        assert!(open > 100, "{open}");
    }
}
