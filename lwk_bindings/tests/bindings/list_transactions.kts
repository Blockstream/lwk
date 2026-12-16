import lwk.*

val node = LwkTestEnv() // launch electrs and elementsd
val network = Network.regtestDefault()

val client = ElectrumClient.fromUrl(node.electrumUrl())

val mnemonic =
        Mnemonic(
                "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
        )

val signer = Signer(mnemonic, network)
val desc = signer.wpkhSlip77Descriptor()

assert(desc.toString() == "ct(slip77(9c8e4f05c7711a98c838be228bcb84924d4570ca53f35fa1c793e58841d47023),elwpkh([73c5da0a/84'/1'/0']tpubDC8msFGeGuwnKG9Upg7DM2b4DaRqg3CUZa5g8v2SRQ6K4NSkxUgd7HsL2XVWbVm39yBA4LAxysQAm397zwQSQoQgewGiYZqrA9DsP4zbQ1M/<0;1>/*))#2e4n992d")

val w = Wollet(network, desc, null)

// Receive some funds
val txid = node.sendToAddress(w.address(null).address(), 100000UL, null)
w.waitForTx(txid, client)

assert(w.transactions().size == 1)
