//! Hosting and joining as scripts ask for it.

mod common;

use common::*;
use game_script::{FoundGame, HostWish, Invitation, MeetHost, Side, Standing};

#[derive(Debug, Default)]
struct Desk {
    said: Vec<String>,
    standing: Standing,
}

impl MeetHost for Desk {
    fn host(&mut self, wish: HostWish) -> Result<(), String> {
        self.said.push(format!("{wish:?}"));
        self.standing = Standing::Hosting;
        Ok(())
    }

    fn join(&mut self, address: &str, name: Option<String>) -> Result<(), String> {
        self.said.push(format!("{address} {name:?}"));
        Err("nobody is there".to_owned())
    }

    fn leave(&mut self) {
        self.standing = Standing::Alone;
    }

    fn standing(&self) -> (Standing, Option<String>) {
        (self.standing, Some("the server has stopped".to_owned()))
    }

    fn invitation(&self) -> Option<Invitation> {
        (self.standing == Standing::Hosting).then(|| Invitation {
            address: "192.0.2.7:7777".to_owned(),
            key: "5f3c".to_owned(),
        })
    }

    fn nearby(&mut self) -> Vec<FoundGame> {
        vec![FoundGame {
            address: "192.0.2.8:7777#aa".to_owned(),
            name: "Ada".to_owned(),
            level: "yard".to_owned(),
            players: 2,
            most: 4,
        }]
    }
}

#[test]
fn a_menu_hosts_joins_and_leaves() {
    let mut game = single(
        r#"
        function client_start()
            print(net.state())
            print(net.host({ level = "yard", name = "Bo", players = 4, port = 81 }))
            print(net.state())
            print(net.address())
            print(net.join("192.0.2.9", { name = "Bo" }))
            net.leave()
            print(net.address())
            local found = net.nearby()[1]
            print(found.name, found.address, found.level, found.players, found.most)
            print(pcall(net.host, { players = 1.5 }))
            print(pcall(net.host, { port = 99999 }))
        end
        function control() print(pcall(net.leave)) end
        function frame_update() print(pcall(net.leave)) end
        "#,
    );
    game.parts().1.desk = Some(Box::new(Desk::default()));
    steps(&mut game, 2);
    let said = printed(&game).join("\n");
    for part in [
        "alone the server has stopped\ntrue nil\nhosting the server has stopped\n",
        "192.0.2.7:7777 5f3c\nfalse nobody is there\nnil nil\n",
        "Ada 192.0.2.8:7777#aa yard 2 4\n",
        "option `players` must be a whole number from 1 to 256",
        "option `port` must be a whole number from 0 to 65535",
        "`net.leave` does not work in `control`",
        "`net.leave` changes the game, so it works in fixed steps only",
    ] {
        assert!(said.contains(part), "{part}\n---\n{said}");
    }
}

#[test]
fn a_game_without_others_says_so_and_a_server_has_no_player_to_ask() {
    let source = r#"
        function start()
            print(net.state())
            print(pcall(net.host))
        end
    "#;
    let mut game = single(source);
    steps(&mut game, 1);
    let no = "true false this game cannot be played with others";
    assert_eq!(printed(&game), ["alone nil", no]);

    let mut game = single(source);
    game.parts().1.side = Side {
        server: true,
        shows: false,
    };
    steps(&mut game, 1);
    let said = printed(&game).join("\n");
    assert!(
        said.contains("`net.host` is for players, and nobody plays at this computer"),
        "{said}"
    );
}
