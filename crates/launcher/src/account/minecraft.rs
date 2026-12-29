//! From a token of Microsoft to one of the game: Xbox Live, the token of Xbox for
//! Minecraft's services, those services, and there whether the game is owned and
//! under which name.

use std::time::Duration;

use reqwest::StatusCode;
use serde::Deserialize;
use serde::de::IgnoredAny;
use tokio::time::Instant;
use zeroize::Zeroizing;

use super::{Asker, Live, Out, Player, Session, Token, parse};

/// The longest a token for the game is believed to hold, whatever is said.
const MAX_LIFE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Deserialize)]
struct Xbox {
    #[serde(rename = "Token")]
    token: Token,
}

#[derive(Deserialize)]
struct Xsts {
    #[serde(rename = "Token")]
    token: Token,
    #[serde(rename = "DisplayClaims")]
    claims: Claims,
}

#[derive(Deserialize)]
struct Claims {
    xui: Vec<User>,
}

#[derive(Deserialize)]
struct User {
    uhs: Token,
}

/// Why Xbox gives no token. The number says which rule it was, such as a child's
/// account or a country without Xbox.
#[derive(Deserialize)]
struct Refused {
    #[serde(rename = "XErr")]
    _number: IgnoredAny,
}

#[derive(Deserialize)]
struct Entered {
    access_token: Token,
    expires_in: u64,
}

#[derive(Deserialize)]
struct Owned {
    #[serde(default)]
    items: Vec<Item>,
}

/// The names are not in any documentation of Mojang, only in what others have seen.
#[derive(Deserialize)]
struct Item {
    name: String,
}

impl Item {
    /// The game for this PC, bought or by a subscription. Not the Bedrock edition,
    /// `product_minecraft_bedrock`, nor another game.
    fn is_the_game(&self) -> bool {
        matches!(self.name.as_str(), "product_minecraft" | "game_minecraft")
            || self.name.starts_with("product_game_pass")
    }
}

#[derive(Deserialize)]
struct Profile {
    id: String,
    name: String,
}

pub(super) async fn enter(asker: &Asker, access: &Token) -> Result<Live, Out> {
    let ends = &asker.ends;
    // A `Token` holds nothing that would have to be escaped in JSON.
    let body = [
        r#"{"Properties":{"AuthMethod":"RPS","SiteName":"user.auth.xboxlive.com","RpsTicket":"d="#,
        access.expose(),
        r#""},"RelyingParty":"http://auth.xboxlive.com","TokenType":"JWT"}"#,
    ];
    let request = asker.post_json(format!("{}/user/authenticate", ends.live), &body);
    let live: Xbox = asker.ask("Xbox Live", request).await?.good()?;

    let body = [
        r#"{"Properties":{"SandboxId":"RETAIL","UserTokens":[""#,
        live.token.expose(),
        r#""]},"RelyingParty":"rp://api.minecraftservices.com/","TokenType":"JWT"}"#,
    ];
    let request = asker.post_json(format!("{}/xsts/authorize", ends.xsts), &body);
    let said = asker.ask("Xbox", request).await?;
    if !said.status.is_success() && parse::<Refused>(&said.body).is_ok() {
        return Err(Out::XboxRefused);
    }
    let xsts: Xsts = said.good()?;
    let user = xsts.claims.xui.first().ok_or(Out::Broken)?;

    let body = [
        r#"{"identityToken":"XBL3.0 x="#,
        user.uhs.expose(),
        ";",
        xsts.token.expose(),
        r#""}"#,
    ];
    let url = format!("{}/authentication/login_with_xbox", ends.game);
    let asked = Instant::now();
    let said = asker.ask("Minecraft", asker.post_json(url, &body)).await?;
    let entered: Entered = said.good()?;
    let life = Duration::from_secs(entered.expires_in).min(MAX_LIFE);

    let get = |path| {
        let request = asker.client.get(format!("{}{path}", ends.game));
        request.bearer_auth(entered.access_token.expose())
    };
    let said = asker.ask("what is owned", get("/entitlements/mcstore"));
    let owned: Owned = said.await?.good()?;
    let said = asker.ask("the name", get("/minecraft/profile")).await?;
    if said.status == StatusCode::NOT_FOUND {
        // Only here: a game that comes with a subscription is not always listed, but
        // whoever has a name may play.
        return Err(if owned.items.iter().any(Item::is_the_game) {
            Out::NoName
        } else {
            Out::NotOwned
        });
    }
    let profile: Profile = said.good()?;
    Ok(Live {
        session: Session {
            player: Player::new(profile.name, &profile.id).ok_or(Out::Broken)?,
            token: entered.access_token,
            unsaved: false,
        },
        until: asked + life,
    })
}

impl Asker {
    /// `body` is JSON in pieces, some of which are secret.
    fn post_json(&self, url: String, body: &[&str]) -> reqwest::RequestBuilder {
        // Joined in one step: what a buffer leaves when it grows is not wiped.
        let body = Zeroizing::new(body.concat().into_bytes());
        self.post(url, "application/json", body)
    }
}
