use clap::{Arg, Command};
use log::debug;
use rudderanalytics::message::Message;
use rudderanalytics::SyncRudderAnalytics;
use std::error::Error;
use std::io;

fn build_cli() -> Command {
    Command::new("Rudderanalytics")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Sends analytics events to RudderStack")
        .arg(
            Arg::new("write-key")
                .help("Write key to send message with")
                .short('w')
                .long("write-key")
                .required(true),
        )
        .arg(
            Arg::new("data-plane-url")
                .help("Base url to send to your data")
                .short('d')
                .long("data-plane-url")
                .required(true),
        )
        .subcommand(Command::new("identify").about("Send an identify event"))
        .subcommand(Command::new("track").about("Send a track event"))
        .subcommand(Command::new("page").about("Send a page event"))
        .subcommand(Command::new("screen").about("Send a screen event"))
        .subcommand(Command::new("group").about("Send a group event"))
        .subcommand(Command::new("alias").about("Send an alias event"))
        .arg_required_else_help(true)
        .subcommand_required(true)
}

fn main() -> Result<(), Box<dyn Error>> {
    env_logger::init();
    let matches = build_cli().get_matches();

    let write_key = matches.get_one::<String>("write-key").unwrap().to_owned();
    let data_plane_url = matches
        .get_one::<String>("data-plane-url")
        .unwrap()
        .to_owned();

    debug!("Supplied CLI args:-");
    debug!("write-key: {}", write_key);
    debug!("data-plane-url: {}", data_plane_url);

    let rudderanalytics = SyncRudderAnalytics::load(write_key, data_plane_url);

    fn read_stdin_line() -> String {
        let mut cmd_ln_inp = String::new();
        io::stdin()
            .read_line(&mut cmd_ln_inp)
            .expect("Failed to read input");
        cmd_ln_inp
    }

    let message = match matches.subcommand_name() {
        Some("identify") => Message::Identify(serde_json::from_str(&read_stdin_line())?),
        Some("track") => Message::Track(serde_json::from_str(&read_stdin_line())?),
        Some("page") => Message::Page(serde_json::from_str(&read_stdin_line())?),
        Some("screen") => Message::Screen(serde_json::from_str(&read_stdin_line())?),
        Some("group") => Message::Group(serde_json::from_str(&read_stdin_line())?),
        Some("alias") => Message::Alias(serde_json::from_str(&read_stdin_line())?),
        Some(_) => panic!("unknown message type"),
        None => panic!("subcommand is required"),
    };

    Ok(rudderanalytics.send(&message)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        build_cli().debug_assert();
    }

    #[test]
    fn parses_short_and_long_flags_with_subcommand() {
        let matches = build_cli()
            .try_get_matches_from([
                "rudderanalytics",
                "-w",
                "test-write-key",
                "-d",
                "https://dataplane.example.com",
                "track",
            ])
            .unwrap();

        assert_eq!(
            matches.get_one::<String>("write-key").map(String::as_str),
            Some("test-write-key")
        );
        assert_eq!(
            matches
                .get_one::<String>("data-plane-url")
                .map(String::as_str),
            Some("https://dataplane.example.com")
        );
        assert_eq!(matches.subcommand_name(), Some("track"));
    }

    #[test]
    fn supports_all_event_subcommands() {
        for subcommand in ["identify", "track", "page", "screen", "group", "alias"] {
            let matches = build_cli()
                .try_get_matches_from([
                    "rudderanalytics",
                    "--write-key",
                    "wk",
                    "--data-plane-url",
                    "https://dataplane.example.com",
                    subcommand,
                ])
                .unwrap();

            assert_eq!(matches.subcommand_name(), Some(subcommand));
        }
    }

    #[test]
    fn rejects_missing_subcommand() {
        let err = build_cli()
            .try_get_matches_from([
                "rudderanalytics",
                "-w",
                "wk",
                "-d",
                "https://dataplane.example.com",
            ])
            .unwrap_err();

        assert_eq!(err.kind(), clap::error::ErrorKind::MissingSubcommand);
    }

    #[test]
    fn displays_help_when_no_arguments_provided() {
        let err = build_cli()
            .try_get_matches_from(["rudderanalytics"])
            .unwrap_err();

        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }
}
