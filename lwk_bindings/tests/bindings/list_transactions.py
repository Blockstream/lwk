from lwk import *
import time

mnemonic = Mnemonic("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about")
node = LwkTestEnv() # launch electrs, waterfalls and elementsd
network = Network.regtest_default()

client = ElectrumClient.from_url(node.electrum_url())
client.ping()

signer = Signer(mnemonic, network)
desc = signer.wpkh_slip77_descriptor()

assert(str(desc) == "ct(slip77(9c8e4f05c7711a98c838be228bcb84924d4570ca53f35fa1c793e58841d47023),elwpkh([73c5da0a/84'/1'/0']tpubDC8msFGeGuwnKG9Upg7DM2b4DaRqg3CUZa5g8v2SRQ6K4NSkxUgd7HsL2XVWbVm39yBA4LAxysQAm397zwQSQoQgewGiYZqrA9DsP4zbQ1M/<0;1>/*))#2e4n992d")

wollet = Wollet(network, desc, datadir=None)

# Receive some funds and spend part of them, so that the first transaction has no unspent outputs
funding_txid = node.send_to_address(wollet.address(None).address(), 100000, asset=None)
wollet.wait_for_tx(funding_txid, client)

builder = network.tx_builder()
builder.add_lbtc_recipient(node.get_new_address(), 1000)
pset = signer.sign(builder.finish(wollet))
spending_txid = client.broadcast(wollet.finalize(pset).extract_tx())
wollet.wait_for_tx(spending_txid, client)
node.generate(1)

txs = wollet.transactions()
assert(len(txs) == 2)
balance = wollet.balance()

# Fetch transactions using waterfalls and utxos only
b = WaterfallsClientBuilder(
    base_url=node.waterfalls_url(),
    network=network,
    utxo_only=True,
)
client_utxo_only = WaterfallsClient.from_builder(b)
b = WolletBuilder(network, desc)
b.utxo_only(True)
wollet_utxo_only = b.build()
time.sleep(5) # wait for waterfalls to index the new block
update = client_utxo_only.full_scan(wollet_utxo_only)
wollet_utxo_only.apply_update(update)

txs_utxo_only = wollet_utxo_only.transactions()
assert(len(txs_utxo_only) == 1)
balance_utxo_only = wollet_utxo_only.balance()

lbtc = balance.pop(network.policy_asset())
lbtc_utxo_only = balance_utxo_only.pop(network.policy_asset())
assert(lbtc == lbtc_utxo_only)

assert(balance == balance_utxo_only)
