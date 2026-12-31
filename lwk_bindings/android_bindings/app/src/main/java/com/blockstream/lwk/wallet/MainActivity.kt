package com.blockstream.lwk.wallet

import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Bundle
import android.text.InputType
import android.view.View
import android.view.WindowManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import lwk.Address
import lwk.ElectrumClient
import lwk.Mnemonic
import lwk.Network
import lwk.Signer
import lwk.TxBuilder
import lwk.Wollet
import java.io.File
import java.util.concurrent.Executors

class MainActivity : Activity() {
    private val worker = Executors.newSingleThreadExecutor()
    private lateinit var vault: SeedVault
    private var pendingSeed: String? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        vault = SeedVault(this)

        worker.execute {
            try {
                val seed = vault.read()
                runOnUiThread {
                    if (seed == null) showSetup() else openWallet(seed)
                }
            } catch (error: Exception) {
                runOnUiThread {
                    showSetup()
                    showError("بازکردن کیف پول ناموفق بود: ${error.message ?: error.javaClass.simpleName}")
                }
            }
        }
    }

    override fun onDestroy() {
        worker.shutdownNow()
        super.onDestroy()
    }

    private fun showSetup() {
        val content = column()
        content.addView(title("کیف پول Liquid"))
        content.addView(text("شبکه: Liquid Mainnet — تراکنش‌ها با دارایی واقعی انجام می‌شوند."))
        content.addView(text("برای ساخت کیف پول، عبارت بازیابی ۱۲ کلمه‌ای را آفلاین یادداشت کنید. هرگز آن را برای کسی نفرستید."))

        val create = button("ساخت کیف پول جدید")
        create.setOnClickListener {
            create.isEnabled = false
            worker.execute {
                try {
                    val seed = Mnemonic.fromRandom(12).toString()
                    runOnUiThread { showBackup(seed) }
                } catch (error: Exception) {
                    runOnUiThread {
                        create.isEnabled = true
                        showError("ساخت کیف پول ناموفق بود: ${error.message ?: error.javaClass.simpleName}")
                    }
                }
            }
        }
        content.addView(create)

        val import = button("بازیابی کیف پول با عبارت موجود")
        import.setOnClickListener { showImport() }
        content.addView(import)
        setContentView(scroller(content))
    }

    private fun showImport() {
        val content = column()
        content.addView(title("بازیابی کیف پول"))
        content.addView(text("عبارت بازیابی را فقط روی دستگاه خود وارد کنید."))

        val seedInput = android.widget.EditText(this).apply {
            hint = "۱۲ یا ۲۴ کلمه"
            inputType = android.text.InputType.TYPE_CLASS_TEXT or
                android.text.InputType.TYPE_TEXT_FLAG_MULTI_LINE or
                android.text.InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            isSingleLine = false
            minLines = 3
            textDirection = View.TEXT_DIRECTION_LTR
            isSaveEnabled = false
        }
        content.addView(seedInput)

        val restore = button("بازیابی و ذخیره رمزگذاری‌شده")
        restore.setOnClickListener {
            val seed = seedInput.text.toString().trim().lowercase()
            if (seed.isBlank()) {
                showError("عبارت بازیابی را وارد کنید.")
                return@setOnClickListener
            }
            restore.isEnabled = false
            worker.execute {
                try {
                    val validated = Mnemonic(seed).toString()
                    vault.write(validated)
                    runOnUiThread { openWallet(validated) }
                } catch (error: Exception) {
                    runOnUiThread {
                        restore.isEnabled = true
                        showError("بازیابی ناموفق بود: ${error.message ?: error.javaClass.simpleName}")
                    }
                }
            }
        }
        content.addView(restore)
        content.addView(button("بازگشت").apply { setOnClickListener { showSetup() } })
        setContentView(scroller(content))
    }

    private fun showBackup(seed: String) {
        pendingSeed = seed
        val content = column()
        content.addView(title("عبارت بازیابی"))
        content.addView(text("این عبارت را روی کاغذ و در جای امن یادداشت کنید. هرکس آن را داشته باشد می‌تواند دارایی‌ها را خرج کند."))
        content.addView(text(seed).apply {
            textDirection = View.TEXT_DIRECTION_LTR
            textSize = 20f
            setPadding(16, 24, 16, 24)
        })

        val saved = button("عبارت را یادداشت کردم و ادامه می‌دهم")
        saved.setOnClickListener {
            val phrase = pendingSeed ?: return@setOnClickListener
            saved.isEnabled = false
            worker.execute {
                try {
                    vault.write(phrase)
                    runOnUiThread {
                        pendingSeed = null
                        openWallet(phrase)
                    }
                } catch (error: Exception) {
                    runOnUiThread {
                        saved.isEnabled = true
                        showError("ذخیره کیف پول ناموفق بود: ${error.message ?: error.javaClass.simpleName}")
                    }
                }
            }
        }
        content.addView(saved)
        content.addView(button("لغو").apply {
            setOnClickListener {
                pendingSeed = null
                showSetup()
            }
        })
        setContentView(scroller(content))
    }

    private fun openWallet(seed: String) {
        val content = column()
        content.addView(title("کیف پول Liquid"))
        content.addView(text("Mainnet • دارایی واقعی"))
        content.addView(text("نسخه نمونه دریافت، نمایش موجودی/تراکنش‌ها و ارسال LBTC را دارد. پیش از ارسال، جزئیات را بررسی کنید."))
        val addressView = text("در حال آماده‌سازی آدرس…").apply {
            textDirection = View.TEXT_DIRECTION_LTR
            setTextIsSelectable(true)
        }
        content.addView(addressView)
        val copyAddress = button("کپی آدرس دریافت")
        copyAddress.isEnabled = false
        content.addView(copyAddress)
        val send = button("ارسال LBTC")
        send.isEnabled = false
        content.addView(send)
        val status = text("در حال اتصال و همگام‌سازی…")
        content.addView(status)
        val balanceView = text("")
        content.addView(balanceView)
        content.addView(title("تراکنش‌ها"))
        val transactionsView = text("در حال بارگذاری…")
        content.addView(transactionsView)
        val refresh = button("همگام‌سازی دوباره")
        content.addView(refresh)
        setContentView(scroller(content))

        refresh.isEnabled = false
        worker.execute {
            try {
                val network = Network.mainnet()
                val signer = Signer(Mnemonic(seed), network)
                val descriptor = signer.wpkhSlip77Descriptor()
                val walletDirectory = File(filesDir, "wallet-${descriptor.dwid(network)}")
                val wallet = Wollet(network, descriptor, walletDirectory.absolutePath)
                val client = network.defaultElectrumClient()
                val address = wallet.address(null).address()

                runOnUiThread {
                    addressView.text = address
                    copyAddress.isEnabled = true
                    copyAddress.setOnClickListener {
                        val clipboard = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                        clipboard.setPrimaryClip(ClipData.newPlainText("Liquid address", address))
                        Toast.makeText(this, "آدرس کپی شد", Toast.LENGTH_SHORT).show()
                    }
                    send.setOnClickListener {
                        showSendForm(network, signer, wallet, client, seed, send)
                    }
                }

                runOnUiThread {
                    refresh.isEnabled = false
                    refresh.setOnClickListener {
                        refresh.isEnabled = false
                        send.isEnabled = false
                        sync(wallet, client, status, balanceView, transactionsView, refresh, send)
                    }
                    sync(wallet, client, status, balanceView, transactionsView, refresh, send)
                }
            } catch (error: Exception) {
                runOnUiThread {
                    status.text = "خطا: ${error.message ?: error.javaClass.simpleName}"
                    refresh.isEnabled = true
                }
            }
        }
    }

    private fun showSendForm(
        network: Network,
        signer: Signer,
        wallet: Wollet,
        client: ElectrumClient,
        seed: String,
        sendButton: Button
    ) {
        val content = column()
        content.addView(title("ارسال LBTC"))
        content.addView(text("شبکه Mainnet است؛ تراکنش پس از تأیید نهایی برگشت‌پذیر نیست."))

        val addressInput = EditText(this).apply {
            hint = "آدرس Liquid گیرنده"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            textDirection = View.TEXT_DIRECTION_LTR
        }
        content.addView(addressInput)

        val amountInput = EditText(this).apply {
            hint = "مبلغ LBTC (مثلاً 0.001)"
            inputType = InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_FLAG_DECIMAL
            textDirection = View.TEXT_DIRECTION_LTR
        }
        content.addView(amountInput)

        val continueButton = button("بازبینی تراکنش")
        content.addView(continueButton)
        content.addView(button("بازگشت").apply { setOnClickListener { openWallet(seed) } })
        setContentView(scroller(content))

        continueButton.setOnClickListener {
            val addressText = addressInput.text.toString().trim()
            val amount = try {
                parseLbtcSatoshi(amountInput.text.toString())
            } catch (error: IllegalArgumentException) {
                showError(error.message ?: "مبلغ نامعتبر است.")
                return@setOnClickListener
            }
            if (addressText.isEmpty()) {
                showError("آدرس گیرنده را وارد کنید.")
                return@setOnClickListener
            }

            continueButton.isEnabled = false
            worker.execute {
                try {
                    val address = Address(addressText)
                    val builder = TxBuilder(network)
                    builder.addLbtcRecipient(address, amount)
                    val pset = builder.finish(wallet)
                    val balance = wallet.psetDetails(pset).balance()
                    val recipient = balance.recipients().singleOrNull()
                        ?: error("گیرنده تراکنش قابل تأیید نیست.")
                    val reviewedAddress = recipient.address()?.toString()
                        ?: error("آدرس گیرنده در تراکنش قابل تأیید نیست.")
                    val reviewedAmount = recipient.value()
                        ?: error("مبلغ گیرنده در تراکنش قابل تأیید نیست.")
                    check(reviewedAddress == address.toString() && reviewedAmount == amount) {
                        "جزئیات گیرنده با درخواست شما مطابقت ندارد."
                    }
                    val fee = balance.feesIn(network.policyAsset())

                    runOnUiThread {
                        showTransactionReview(
                            reviewedAddress,
                            reviewedAmount,
                            fee
                        ) {
                            continueButton.isEnabled = false
                            sendButton.isEnabled = false
                            Toast.makeText(this, "در حال امضا و ارسال…", Toast.LENGTH_SHORT).show()
                            worker.execute {
                                try {
                                    val signed = signer.sign(pset)
                                    val finalized = wallet.finalize(signed).finalize()
                                    val txid = client.broadcast(finalized).toString()
                                    runOnUiThread {
                                        Toast.makeText(
                                            this,
                                            "تراکنش ارسال شد: $txid",
                                            Toast.LENGTH_LONG
                                        ).show()
                                        openWallet(seed)
                                    }
                                } catch (error: Exception) {
                                    runOnUiThread {
                                        continueButton.isEnabled = true
                                        sendButton.isEnabled = true
                                        showError("ارسال ناموفق بود: ${error.message ?: error.javaClass.simpleName}")
                                    }
                                }
                            }
                        }
                        continueButton.isEnabled = true
                    }
                } catch (error: Exception) {
                    runOnUiThread {
                        continueButton.isEnabled = true
                        showError("ساخت تراکنش ناموفق بود: ${error.message ?: error.javaClass.simpleName}")
                    }
                }
            }
        }
    }

    private fun showTransactionReview(
        address: String,
        amountSatoshi: ULong,
        feeSatoshi: ULong,
        onConfirm: () -> Unit
    ) {
        AlertDialog.Builder(this)
            .setTitle("تأیید نهایی ارسال")
            .setMessage(
                "شبکه: Liquid Mainnet\n\n" +
                    "گیرنده:\n$address\n\n" +
                    "مبلغ: ${formatLbtc(amountSatoshi)} LBTC\n" +
                    "کارمزد: $feeSatoshi sat LBTC\n\n" +
                    "آدرس و مبلغ را بررسی کنید. پس از ارسال، تراکنش برگشت‌پذیر نیست."
            )
            .setNegativeButton("لغو", null)
            .setPositiveButton("تأیید و ارسال") { _, _ -> onConfirm() }
            .show()
    }

    private fun parseLbtcSatoshi(raw: String): ULong {
        val normalized = raw.trim().map { char ->
            when (char) {
                in '۰'..'۹' -> '0' + (char - '۰')
                in '٠'..'٩' -> '0' + (char - '٠')
                '٫' -> '.'
                else -> char
            }
        }.joinToString("")
        val parts = normalized.split('.')
        require(parts.size <= 2 && parts[0].isNotEmpty()) { "مبلغ LBTC نامعتبر است." }
        require(parts.all { part -> part.all(Char::isDigit) }) { "فقط عدد و نقطه اعشار وارد کنید." }
        val fractionText = parts.getOrElse(1) { "" }
        require(fractionText.length <= 8) { "دقت مبلغ حداکثر ۸ رقم اعشار است." }

        val whole = parts[0].toULongOrNull()
            ?: throw IllegalArgumentException("مبلغ LBTC نامعتبر است.")
        val fraction = fractionText.padEnd(8, '0').ifEmpty { "0" }.toULong()
        val unitsPerLbtc = 100_000_000UL
        require(whole <= (ULong.MAX_VALUE - fraction) / unitsPerLbtc) {
            "مبلغ LBTC بیش از حد بزرگ است."
        }
        val amount = whole * unitsPerLbtc + fraction
        require(amount > 0UL) { "مبلغ باید بیشتر از صفر باشد." }
        return amount
    }

    private fun formatLbtc(satoshi: ULong): String {
        val unitsPerLbtc = 100_000_000UL
        val whole = satoshi / unitsPerLbtc
        val fraction = (satoshi % unitsPerLbtc).toString().padStart(8, '0')
        return "$whole.$fraction"
    }

    private fun sync(
        wallet: Wollet,
        client: ElectrumClient,
        status: TextView,
        balanceView: TextView,
        transactionsView: TextView,
        refresh: Button,
        send: Button
    ) {
        worker.execute {
            try {
                val update = client.fullScan(wallet)
                if (update != null) wallet.applyUpdate(update)
                val balances = wallet.balance().entries
                    .sortedBy { it.key.toString() }
                    .joinToString("\n") { "${it.key}: ${it.value} sat" }
                    .ifEmpty { "موجودی: صفر" }
                val transactions = wallet.transactions()
                    .joinToString("\n\n") { tx ->
                        val amounts = tx.balance().entries.joinToString { "${it.value} sat ${it.key}" }
                        "${tx.type_()} • ${tx.txid()}\n${amounts.ifEmpty { "بدون تغییر خالص موجودی" }}"
                    }
                    .ifEmpty { "تراکنشی پیدا نشد." }

                runOnUiThread {
                    status.text = "همگام‌سازی کامل شد."
                    balanceView.text = "موجودی (مقادیر به sat):\n$balances"
                    transactionsView.text = transactions
                    refresh.isEnabled = true
                    send.isEnabled = true
                }
            } catch (error: Exception) {
                runOnUiThread {
                    status.text = "همگام‌سازی ناموفق بود: ${error.message ?: error.javaClass.simpleName}"
                    refresh.isEnabled = true
                    send.isEnabled = false
                }
            }
        }
    }

    private fun showError(message: String) {
        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
    }

    private fun scroller(content: View): ScrollView =
        ScrollView(this).apply { addView(content) }

    private fun column(): LinearLayout =
        LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutDirection = View.LAYOUT_DIRECTION_RTL
            setPadding(24, 24, 24, 24)
        }

    private fun title(value: String): TextView =
        text(value).apply {
            textSize = 24f
            setPadding(0, 12, 0, 16)
        }

    private fun text(value: String): TextView =
        TextView(this).apply {
            text = value
            textSize = 16f
            setPadding(0, 8, 0, 8)
        }

    private fun button(value: String): Button =
        Button(this).apply {
            text = value
            isAllCaps = false
        }
}
