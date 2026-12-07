//! Decommissioning: a threshold of nodes export their rugpull secrets and
//! `picomint-rugpull` drains the mint wallet to a bitcoind address.

use anyhow::{Context, ensure};
use bitcoincore_rpc::RpcApi;
use picomint_core::NumNodes;
use tokio::task::block_in_place;
use tracing::info;

use crate::cli;
use crate::env::{NUM_NODES, TestEnv, bitcoind_url, retry};

pub async fn run_test(env: &TestEnv) -> anyhow::Result<()> {
    let threshold = NumNodes::from(NUM_NODES).threshold();

    let data_dirs: Vec<_> = (0..threshold)
        .map(|node| cli::node_data_dir(&env.data_dir, node))
        .collect();

    // A rugpull secret names the tweak of the mint UTXO its node currently
    // holds, and the tool only finds a confirmed one. The restored nodes
    // are still catching up when the restore test ends, so wait until
    // every exporting node holds the same transaction tip and nothing is
    // pending, mining a block per attempt since confirmations are the work.
    info!("waiting for {threshold} nodes to agree on a confirmed mint utxo");
    retry("nodes agree on the mint utxo", || {
        let data_dirs = data_dirs.clone();
        async move {
            env.mine_blocks(1);

            let tips = data_dirs
                .iter()
                .map(|data_dir| {
                    ensure!(
                        cli::node_onchain_pending(data_dir)?.txs.is_empty(),
                        "mint txs still pending"
                    );
                    Ok(cli::node_onchain_status(data_dir)?.tx_tip)
                })
                .collect::<anyhow::Result<Vec<_>>>()?;

            ensure!(
                tips[0].is_some() && tips.iter().all(|tip| *tip == tips[0]),
                "nodes disagree on the mint transaction tip: {tips:?}"
            );

            Ok(())
        }
    })
    .await?;

    info!("exporting rugpull secrets from {threshold} nodes");
    let secrets = data_dirs
        .iter()
        .enumerate()
        .map(|entry| {
            let file = env.data_dir.join(format!("rugpull-{}.json", entry.0));
            cli::node_onchain_rugpull(entry.1, &file).map(|()| file)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;

    let destination = block_in_place(|| env.bitcoind.get_new_address(None, None))?
        .require_network(bitcoin::Network::Regtest)?;

    info!("draining the mint wallet to {destination}");
    let report = cli::rugpull(NUM_NODES, &destination, &bitcoind_url(), &secrets)?;

    let value = report["value_sat"]
        .as_u64()
        .context("rugpull report carries no value")?;

    env.mine_blocks(1);

    let received = block_in_place(|| env.bitcoind.get_received_by_address(&destination, Some(1)))?;

    ensure!(
        received.to_sat() == value,
        "swept {value} sat but {destination} received {received}"
    );

    info!("rugpull OK: {value} sat in {}", report["txid"]);
    Ok(())
}
