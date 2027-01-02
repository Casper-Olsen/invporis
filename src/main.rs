mod cli;
mod command;
mod config;
mod data;
mod domain;
mod integration;
mod path;

use clap::Parser;

use crate::{cli::command::RootCommand, config::Config, data::db::DbLocation};

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    env_logger::init();

    let command = RootCommand::parse();

    // Use an async block so we can use `?` and still handle all errors in one place
    let result = async {
        let config = Config::load()?;
        execute(command, DbLocation::Persisted, config).await
    }
    .await;

    if let Err(error) = result {
        // Print the error with its full cause chain
        eprintln!("fatal: {error:#}");
        std::process::exit(1);
    }
}

async fn execute(
    root_command: RootCommand,
    db_location: DbLocation,
    config: Config,
) -> Result<(), anyhow::Error> {
    command::execute(root_command, db_location, config).await
}

#[cfg(test)]
mod tests {
    use chrono::Local;
    use rust_decimal::dec;

    use crate::{
        cli::command::{AddEquityArgs, Commands, RootCommand},
        config::Config,
        data::db::DbLocation,
        domain::currency::TargetCurrency,
        execute,
    };

    #[tokio::test]
    async fn test_add_trade() {
        let dkk = String::from("DKK");
        let root_command = RootCommand {
            command: Commands::AddEquity(AddEquityArgs {
                event: crate::cli::command::Event::Buy,
                isin: String::from("test"),
                symbol: None,
                quantity: dec!(33),
                price: dec!(100),
                price_currency: dkk.clone(),
                executed_date: Local::now().date_naive(),
                fee_currency: dkk,
                fee: dec!(0),
            }),
        };
        let res = execute(
            root_command,
            DbLocation::InMemory,
            Config {
                target_currency: TargetCurrency::Dkk,
                openfigi_api_key: None,
                alpha_vantage_api_key: None,
                eodhd_api_key: None,
            },
        )
        .await;
        assert!(res.is_ok());
    }
}
