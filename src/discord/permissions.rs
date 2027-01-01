//! The server-wide permissions a member holds, worked out from the server's roles the way Discord
//! does. Channel overwrites are not considered: the bot only asks about server-wide powers.

use std::collections::HashMap;

use serenity::model::Permissions;
use serenity::model::id::{GuildId, RoleId, UserId};

/// `roles` maps every role of the server to the permissions it grants. The `@everyone` role shares
/// the server's id, and every member holds it.
pub fn guild_permissions(
    guild_id: GuildId,
    owner_id: UserId,
    user_id: UserId,
    member_roles: &[RoleId],
    roles: &HashMap<RoleId, Permissions>,
) -> Permissions {
    if user_id == owner_id {
        return Permissions::all();
    }
    let everyone = RoleId::new(guild_id.get());
    let granted = std::iter::once(&everyone)
        .chain(member_roles)
        .filter_map(|role| roles.get(role))
        .fold(Permissions::empty(), |granted, permissions| {
            granted | *permissions
        });
    if granted.contains(Permissions::ADMINISTRATOR) {
        Permissions::all()
    } else {
        granted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUILD: GuildId = GuildId::new(100);
    const OWNER: UserId = UserId::new(1);
    const MEMBER: UserId = UserId::new(2);

    fn roles(grants: &[(u64, Permissions)]) -> HashMap<RoleId, Permissions> {
        grants
            .iter()
            .map(|(id, permissions)| (RoleId::new(*id), *permissions))
            .collect()
    }

    #[test]
    fn the_owner_holds_everything_whatever_the_roles_say() {
        let granted = guild_permissions(GUILD, OWNER, OWNER, &[], &HashMap::new());
        assert_eq!(granted, Permissions::all());
    }

    #[test]
    fn everyone_role_grants_its_permissions_to_every_member() {
        let roles = roles(&[(100, Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES)]);
        let granted = guild_permissions(GUILD, OWNER, MEMBER, &[], &roles);
        assert_eq!(
            granted,
            Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES
        );
    }

    #[test]
    fn a_missing_everyone_role_grants_nothing() {
        let roles = roles(&[(7, Permissions::BAN_MEMBERS)]);
        let granted = guild_permissions(GUILD, OWNER, MEMBER, &[], &roles);
        assert_eq!(granted, Permissions::empty());
    }

    #[test]
    fn held_roles_add_to_everyone() {
        let roles = roles(&[
            (100, Permissions::SEND_MESSAGES),
            (7, Permissions::KICK_MEMBERS),
            (8, Permissions::MANAGE_MESSAGES),
        ]);
        let granted = guild_permissions(
            GUILD,
            OWNER,
            MEMBER,
            &[RoleId::new(7), RoleId::new(8)],
            &roles,
        );
        assert_eq!(
            granted,
            Permissions::SEND_MESSAGES | Permissions::KICK_MEMBERS | Permissions::MANAGE_MESSAGES
        );
    }

    #[test]
    fn roles_that_the_server_does_not_have_are_ignored() {
        let roles = roles(&[
            (100, Permissions::SEND_MESSAGES),
            (7, Permissions::KICK_MEMBERS),
        ]);
        let granted = guild_permissions(GUILD, OWNER, MEMBER, &[RoleId::new(99)], &roles);
        assert_eq!(granted, Permissions::SEND_MESSAGES);
    }

    #[test]
    fn administrator_on_any_role_grants_every_permission() {
        let roles = roles(&[
            (100, Permissions::SEND_MESSAGES),
            (7, Permissions::ADMINISTRATOR),
        ]);
        let granted = guild_permissions(GUILD, OWNER, MEMBER, &[RoleId::new(7)], &roles);
        assert_eq!(granted, Permissions::all());
    }
}
