package io.github.itiwoja.remoru

import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.net.http.SslError
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.SslErrorHandler
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import android.window.OnBackInvokedCallback
import android.window.OnBackInvokedDispatcher
import java.util.Locale

/**
 * ホストが配信する Web を WebView で開く殻。
 * 設計：docs/design/03_architecture.md「Android アプリ（APK）」
 */
class MainActivity : Activity() {

    private lateinit var rootLayout: FrameLayout
    private lateinit var webView: WebView
    private lateinit var setupPanel: View
    private lateinit var urlInput: EditText
    private lateinit var urlError: TextView
    private lateinit var errorPanel: View
    private lateinit var errorTitle: TextView
    private lateinit var errorHint: TextView
    private lateinit var errorDetail: TextView
    private lateinit var updateWebView: Button

    /** 開いている接続先（`#` 以降を除いた URL）。同じオリジンかの判定に使う */
    private var hostUrl: String? = null

    /** 「再試行」で開く URL。トークン付きリンクの読み込みに失敗しても #t=… を失わないよう、ページが読めるまでは full のまま */
    private var retryUrl: String? = null
    private var mainFrameFailed = false
    private var autoRetryError = false
    private var wasPaused = false
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private val networkTracker = NetworkChangeTracker()
    private var fileCallback: ValueCallback<Array<Uri>>? = null

    /**
     * 色を付けた View。uiMode を configChanges で受けて Activity を作り直さないので、
     * ライト・ダークが変わったら applyTheme で塗り直す
     */
    private val paperViews = mutableListOf<View>()
    private val inkViews = mutableListOf<TextView>()

    // Web がドロワーなどを開いている間だけ、戻るを WebView に渡す（Android 13 以上）
    private var backCallback: Any? = null
    private var backCallbackRegistered = false

    // システムバーとカットアウトの大きさ（CSS px）。Web の --android-inset-* に渡す
    private var insetTopCss = 0f
    private var insetRightCss = 0f
    private var insetBottomCss = 0f
    private var insetLeftCss = 0f

    private val prefs by lazy { getSharedPreferences(PREFS, MODE_PRIVATE) }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.VANILLA_ICE_CREAM) {
            // Android 15 以降は既定で edge-to-edge。14 以下も同じように画面端まで広げる
            @Suppress("DEPRECATION")
            window.setDecorFitsSystemWindows(false)
        }
        if (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE != 0) {
            WebView.setWebContentsDebuggingEnabled(true)
        }
        setContentView(buildContent())
        applyTheme()

        val saved = prefs.getString(KEY_HOST_URL, null)?.let { parseHostUrl(it) }
        if (saved == null || intent?.action == ACTION_CHANGE_HOST) {
            showSetup()
        } else {
            open(saved.base, saved.full)
        }
    }

    override fun onStart() {
        super.onStart()
        registerNetworkCallback()
    }

    override fun onResume() {
        super.onResume()
        if (wasPaused) {
            wasPaused = false
            onConnectivityOrResume()
        }
        // 「提供元不明のアプリ」を許可して戻ってきたら、続けて入れる
        val pending = pendingUpdate
        if (pending != null && packageManager.canRequestPackageInstalls()) {
            pendingUpdate = null
            startUpdate(pending)
        } else {
            checkForUpdate()
        }
    }

    override fun onPause() {
        wasPaused = true
        super.onPause()
    }

    override fun onStop() {
        unregisterNetworkCallback()
        super.onStop()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (intent.action == ACTION_CHANGE_HOST) showSetup()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        applyTheme()
    }

    override fun onDestroy() {
        fileCallback?.onReceiveValue(null)
        fileCallback = null
        webView.destroy()
        super.onDestroy()
    }

    @Deprecated("Activity の結果は WebView のファイル選択にだけ使う")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        if (requestCode == REQ_FILE) {
            fileCallback?.onReceiveValue(chosenFiles(resultCode, data))
            fileCallback = null
            return
        }
        @Suppress("DEPRECATION")
        super.onActivityResult(requestCode, resultCode, data)
    }

    /**
     * ファイル選択の結果。複数選ぶ（Web の添付は multiple）と選んだものは ClipData に入り、
     * FileChooserParams.parseResult は data しか見ないので取りこぼす。両方を見る
     */
    private fun chosenFiles(resultCode: Int, data: Intent?): Array<Uri>? {
        if (resultCode != RESULT_OK || data == null) return null
        val clip = data.clipData
        if (clip != null && clip.itemCount > 0) {
            return Array(clip.itemCount) { clip.getItemAt(it).uri }.filterNotNull().toTypedArray().takeIf { it.isNotEmpty() }
        }
        return WebChromeClient.FileChooserParams.parseResult(resultCode, data)
    }

    // --- 画面 ---

    private fun buildContent(): View {
        webView = WebView(this).apply {
            paperViews += this
            configure(this)
        }
        setupPanel = buildSetupPanel()
        errorPanel = buildErrorPanel()

        return FrameLayout(this).apply {
            rootLayout = this
            paperViews += this
            addView(webView, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
            addView(setupPanel, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
            addView(errorPanel, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
            // WebView はシステムバーの裏まで広げて余白は CSS 変数で渡し、IME の分だけ下マージンを空ける。
            // ネイティブのパネルはシステムバーと IME の分だけパディングを空ける
            setOnApplyWindowInsetsListener { _, insets ->
                val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
                val ime = insets.getInsets(WindowInsets.Type.ime())
                val all = insets.getInsets(
                    WindowInsets.Type.systemBars() or WindowInsets.Type.ime() or WindowInsets.Type.displayCutout(),
                )
                setupPanel.setPadding(all.left, all.top, all.right, all.bottom)
                errorPanel.setPadding(all.left, all.top, all.right, all.bottom)

                val lp = webView.layoutParams as FrameLayout.LayoutParams
                if (lp.bottomMargin != ime.bottom) {
                    lp.bottomMargin = ime.bottom
                    webView.layoutParams = lp
                }
                val density = resources.displayMetrics.density.coerceAtLeast(1f)
                insetTopCss = bars.top / density
                insetRightCss = bars.right / density
                insetBottomCss = if (ime.bottom > 0) 0f else bars.bottom / density
                insetLeftCss = bars.left / density
                applyWebInsets()
                WindowInsets.CONSUMED
            }
        }
    }

    private fun applyWebInsets() {
        val js = String.format(
            Locale.US,
            "(()=>{const r=document.documentElement;if(!r)return;const s=r.style;" +
                "s.setProperty('--android-inset-top','%.2fpx');" +
                "s.setProperty('--android-inset-right','%.2fpx');" +
                "s.setProperty('--android-inset-bottom','%.2fpx');" +
                "s.setProperty('--android-inset-left','%.2fpx');})()",
            insetTopCss,
            insetRightCss,
            insetBottomCss,
            insetLeftCss,
        )
        webView.evaluateJavascript(js, null)
    }

    private fun buildSetupPanel(): View {
        urlInput = EditText(this).apply {
            hint = getString(R.string.android_hostUrl)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            imeOptions = EditorInfo.IME_ACTION_GO
            isSingleLine = true
            setOnEditorActionListener { _, actionId, event ->
                val enter = event?.keyCode == KeyEvent.KEYCODE_ENTER && event.action == KeyEvent.ACTION_DOWN
                if (actionId == EditorInfo.IME_ACTION_GO || enter) {
                    submitSetup()
                    true
                } else {
                    false
                }
            }
        }
        urlError = TextView(this).apply {
            setTextColor(getColor(R.color.accent))
            visibility = View.GONE
        }
        val open = Button(this).apply {
            text = getString(R.string.android_open)
            setOnClickListener { submitSetup() }
        }
        return panel(
            title(R.string.android_hostTitle),
            body(getString(R.string.android_hostHint)),
            urlInput,
            urlError,
            buttonRow(open),
        )
    }

    private fun buildErrorPanel(): View {
        errorDetail = body("")
        val retry = Button(this).apply {
            text = getString(R.string.android_retry)
            setOnClickListener { val h = hostUrl; val r = retryUrl; if (h != null && r != null) open(h, r) }
        }
        val change = Button(this).apply {
            text = getString(R.string.android_changeHost)
            setOnClickListener { showSetup() }
        }
        updateWebView = Button(this).apply {
            text = getString(R.string.android_updateWebView)
            visibility = View.GONE
            setOnClickListener {
                val pkg = WebView.getCurrentWebViewPackage()?.packageName ?: "com.google.android.webview"
                openExternal(Uri.parse("https://play.google.com/store/apps/details?id=$pkg"))
            }
        }
        errorTitle = title(R.string.android_loadFailed)
        errorHint = body("")
        return panel(errorTitle, errorHint, errorDetail, buttonRow(updateWebView, retry, change))
    }

    private fun panel(vararg children: View): View {
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val pad = dp(24)
            setPadding(pad, pad, pad, pad)
            for (c in children) {
                addView(c, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT).apply { topMargin = dp(12) })
            }
        }
        // 広い画面でも読みやすい幅にして中央に置く
        val holder = FrameLayout(this).apply {
            addView(column, FrameLayout.LayoutParams(minOf(dp(560), resources.displayMetrics.widthPixels), WRAP_CONTENT, Gravity.CENTER_HORIZONTAL))
        }
        return ScrollView(this).apply {
            isFillViewport = true
            paperViews += this
            visibility = View.GONE
            addView(holder, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        }
    }

    private fun title(res: Int) = TextView(this).apply {
        text = getString(res)
        inkViews += this
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 22f)
        typeface = Typeface.DEFAULT_BOLD
    }

    private fun body(s: String) = TextView(this).apply {
        text = s
        inkViews += this
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
    }

    private fun buttonRow(vararg buttons: Button) = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.END
        for (b in buttons) addView(b, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { marginStart = dp(8) })
    }

    private fun showSetup() {
        errorPanel.visibility = View.GONE
        setupPanel.visibility = View.VISIBLE
        urlError.visibility = View.GONE
        syncBack()
        urlInput.setText(prefs.getString(KEY_HOST_URL, null) ?: "")
        urlInput.requestFocus()
    }

    private fun submitSetup() {
        val parsed = parseHostUrl(urlInput.text.toString())
        if (parsed == null) {
            urlError.text = getString(R.string.android_invalidUrl)
            urlError.visibility = View.VISIBLE
            return
        }
        prefs.edit().putString(KEY_HOST_URL, parsed.base).apply()
        getSystemService(InputMethodManager::class.java)?.hideSoftInputFromWindow(urlInput.windowToken, 0)
        // トークン付きリンクなら、最初の読み込みにだけ #t=… を付けて Web に保存させる
        open(parsed.base, parsed.full)
    }

    private fun showError(
        detail: CharSequence?,
        title: Int = R.string.android_loadFailed,
        hint: Int = R.string.android_loadFailedHint,
        offerWebViewUpdate: Boolean = false,
        allowAutoRetry: Boolean = false,
    ) {
        autoRetryError = allowAutoRetry
        errorTitle.text = getString(title)
        errorHint.text = getString(hint)
        updateWebView.visibility = if (offerWebViewUpdate) View.VISIBLE else View.GONE
        errorDetail.text = detail ?: ""
        errorDetail.visibility = if (detail.isNullOrBlank()) View.GONE else View.VISIBLE
        setupPanel.visibility = View.GONE
        errorPanel.visibility = View.VISIBLE
        syncBack()
    }

    /**
     * 戻るを WebView に渡すか。Web はスマホでドロワー・モーダルなどを開いている間だけ、
     * 同じ URL の履歴を 1 つ積む（web/src/layout/mobile.ts の createBackGuard）。
     * 1 つ前と同じ URL のときだけ戻し、それ以外はふつうに閉じる（前のページへは戻らない）
     */
    private fun webHasLayer(): Boolean {
        if (setupPanel.visibility == View.VISIBLE || errorPanel.visibility == View.VISIBLE) return false
        val list = webView.copyBackForwardList()
        val i = list.currentIndex
        if (i < 1) return false
        return list.getItemAtIndex(i)?.url == list.getItemAtIndex(i - 1)?.url
    }

    private fun syncBack() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val want = webHasLayer()
        if (want == backCallbackRegistered) return
        val cb = (backCallback as? OnBackInvokedCallback)
            ?: OnBackInvokedCallback { webView.goBack() }.also { backCallback = it }
        if (want) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, cb)
        } else {
            onBackInvokedDispatcher.unregisterOnBackInvokedCallback(cb)
        }
        backCallbackRegistered = want
    }

    /** Android 12 以下の戻る（13 以上は呼ばれず、syncBack が受ける） */
    @SuppressLint("GestureBackNavigation")
    @Deprecated("Android 13 以上は syncBack の OnBackInvokedCallback で受ける")
    override fun onBackPressed() {
        if (webHasLayer()) webView.goBack() else super.onBackPressed()
    }

    private fun open(base: String, full: String) {
        hostUrl = base
        retryUrl = full
        mainFrameFailed = false
        autoRetryError = false
        setupPanel.visibility = View.GONE
        errorPanel.visibility = View.GONE
        // Web は古い WebView では JavaScript の構文で止まり、何も出ない画面になる。開く前に断る
        val version = WebView.getCurrentWebViewPackage()?.versionName
        if (!isWebViewSupported(version)) {
            showError(
                "Android System WebView $version",
                title = R.string.android_webViewTooOld,
                hint = R.string.android_webViewTooOldHint,
                offerWebViewUpdate = true,
            )
            return
        }
        webView.loadUrl(full)
    }

    private fun applyTheme() {
        val paper = getColor(R.color.paper)
        val ink = getColor(R.color.ink)
        for (v in paperViews) v.setBackgroundColor(paper)
        for (v in inkViews) v.setTextColor(ink)
        urlInput.setTextColor(ink)
        urlInput.setHintTextColor(ink and 0x00ffffff or 0x80000000.toInt())
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.VANILLA_ICE_CREAM) {
            // Android 14 以下もシステムバーを透明にして、Web の背景をそのまま端まで見せる
            @Suppress("DEPRECATION")
            window.statusBarColor = Color.TRANSPARENT
            @Suppress("DEPRECATION")
            window.navigationBarColor = Color.TRANSPARENT
        }
        window.isStatusBarContrastEnforced = false
        window.isNavigationBarContrastEnforced = false
        val night = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
        val light = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
        window.insetsController?.setSystemBarsAppearance(if (night) 0 else light, light)
    }

    // --- WebView ---

    @SuppressLint("SetJavaScriptEnabled")
    private fun configure(wv: WebView) {
        wv.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            // target="_blank" と window.open も shouldOverrideUrlLoading に来させる
            setSupportMultipleWindows(false)
            javaScriptCanOpenWindowsAutomatically = false
        }
        wv.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                val url = request.url
                if (hostUrl?.let { isSameOrigin(it, url.toString()) } == true) return false
                openExternal(url)
                return true
            }

            override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) {
                syncBack()
            }

            override fun onPageCommitVisible(view: WebView, url: String) {
                applyWebInsets()
            }

            override fun onPageFinished(view: WebView, url: String) {
                applyWebInsets()
                // 読めたら Web がトークンを保存しているので、再試行は # 以降なしでよい
                if (!mainFrameFailed) retryUrl = hostUrl
            }

            override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
                if (request.isForMainFrame) {
                    mainFrameFailed = true
                    showError(error.description, allowAutoRetry = true)
                }
            }

            override fun onReceivedHttpError(view: WebView, request: WebResourceRequest, response: WebResourceResponse) {
                // tailscale serve はホストが止まっていると 502 を返す
                if (request.isForMainFrame && response.statusCode >= 500) {
                    mainFrameFailed = true
                    showError("HTTP ${response.statusCode} ${response.reasonPhrase ?: ""}".trim(), allowAutoRetry = true)
                }
            }

            @SuppressLint("WebViewClientOnReceivedSslError")
            override fun onReceivedSslError(view: WebView, handler: SslErrorHandler, error: SslError) {
                // TLS の誤りは通さない。取り消して理由を出す
                handler.cancel()
                mainFrameFailed = true
                showError("TLS: ${error.url}", allowAutoRetry = false)
            }

            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                if (view !== webView) return true
                recreateWebView()
                return true
            }
        }
        wv.webChromeClient = object : WebChromeClient() {
            override fun onShowFileChooser(
                webView: WebView,
                filePathCallback: ValueCallback<Array<Uri>>,
                fileChooserParams: FileChooserParams,
            ): Boolean {
                fileCallback?.onReceiveValue(null)
                fileCallback = filePathCallback
                return try {
                    @Suppress("DEPRECATION")
                    startActivityForResult(fileChooserParams.createIntent(), REQ_FILE)
                    true
                } catch (_: ActivityNotFoundException) {
                    fileCallback = null
                    false
                }
            }
        }
    }

    private fun registerNetworkCallback() {
        if (networkCallback != null) return
        val cm = getSystemService(ConnectivityManager::class.java) ?: return
        networkTracker.reset()
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                val caps = cm.getNetworkCapabilities(network)
                handleNetworkSnapshot(
                    NetworkSnapshot(
                        networkHandle = network.networkHandle,
                        hasVpn = caps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true,
                        validated = caps?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) == true,
                    ),
                )
            }

            override fun onCapabilitiesChanged(network: Network, networkCapabilities: NetworkCapabilities) {
                handleNetworkSnapshot(
                    NetworkSnapshot(
                        networkHandle = network.networkHandle,
                        hasVpn = networkCapabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN),
                        validated = networkCapabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED),
                    ),
                )
            }

            override fun onLost(network: Network) {
                runOnUiThread {
                    if (!isFinishing && !isDestroyed) networkTracker.onLost(network.networkHandle)
                }
            }
        }
        try {
            cm.registerDefaultNetworkCallback(cb)
            networkCallback = cb
        } catch (_: RuntimeException) {
            // 端末の制限などで登録できなくても通常の再接続で動かす
        }
    }

    private fun unregisterNetworkCallback() {
        val cb = networkCallback ?: return
        networkCallback = null
        try {
            getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(cb)
        } catch (_: RuntimeException) {
            // 既に外れている場合は無視
        }
        networkTracker.reset()
    }

    private fun handleNetworkSnapshot(snapshot: NetworkSnapshot) {
        runOnUiThread {
            if (isFinishing || isDestroyed) return@runOnUiThread
            if (networkTracker.onUpdate(snapshot)) {
                onConnectivityOrResume()
            }
        }
    }

    /** フォアグラウンド復帰・ネットワーク変化時に、エラー画面なら自動再読込し、表示中なら Web へ通知する */
    private fun onConnectivityOrResume() {
        if (setupPanel.visibility == View.VISIBLE) return
        if (errorPanel.visibility == View.VISIBLE) {
            if (autoRetryError) {
                val h = hostUrl
                val r = retryUrl
                if (h != null && r != null) open(h, r)
            }
            return
        }
        notifyWebResume()
    }

    private fun notifyWebResume() {
        webView.evaluateJavascript("window.dispatchEvent(new Event('remoru:resume'))", null)
    }

    /** OS にレンダラープロセスを終了された WebView を作り直して接続先を開き直す */
    private fun recreateWebView() {
        if (isFinishing || isDestroyed) return
        val old = webView
        val lp = old.layoutParams as? FrameLayout.LayoutParams
            ?: FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT)
        paperViews.remove(old)
        rootLayout.removeView(old)
        old.destroy()

        webView = WebView(this).apply {
            paperViews += this
            setBackgroundColor(getColor(R.color.paper))
            configure(this)
        }
        rootLayout.addView(webView, 0, lp)
        syncBack()

        val h = hostUrl
        val r = retryUrl ?: h
        if (h != null && r != null && setupPanel.visibility != View.VISIBLE) {
            open(h, r)
        }
    }

    private fun openExternal(url: Uri) {
        // http(s) と mailto だけ外のアプリに渡す。intent: などは開かない
        val scheme = url.scheme?.lowercase()
        if (scheme != "https" && scheme != "http" && scheme != "mailto") return
        try {
            startActivity(Intent(Intent.ACTION_VIEW, url).addCategory(Intent.CATEGORY_BROWSABLE))
        } catch (_: ActivityNotFoundException) {
            Toast.makeText(this, R.string.android_noBrowser, Toast.LENGTH_SHORT).show()
        }
    }

    // --- APK の更新（docs/design/03_architecture.md「APK の更新」） ---

    /** 「提供元不明のアプリ」の許可を待っている更新 */
    private var pendingUpdate: Updater.Release? = null
    private var updateDialog: AlertDialog? = null

    private fun installedVersion(): String? = packageManager.getPackageInfo(packageName, 0).versionName

    private fun checkForUpdate() {
        val now = System.currentTimeMillis()
        if (updateDialog?.isShowing == true || now - prefs.getLong(KEY_UPDATE_CHECKED, 0) < UPDATE_CHECK_INTERVAL_MS) return
        val installed = installedVersion()
        if (AppVersion.parse(installed) == null) return // 開発のビルドは見ない
        prefs.edit().putLong(KEY_UPDATE_CHECKED, now).apply()
        Thread {
            val release = Updater.findUpdate(installed) ?: return@Thread
            runOnUiThread { if (!isFinishing && !isDestroyed) offerUpdate(release) }
        }.start()
    }

    private fun offerUpdate(release: Updater.Release) {
        if (updateDialog?.isShowing == true) return
        val version = AppVersion.parse(release.tag)?.toString() ?: release.tag
        updateDialog = AlertDialog.Builder(this)
            .setTitle(R.string.android_updateTitle)
            .setMessage(getString(R.string.android_updateMessage).replace("{version}", version))
            .setPositiveButton(R.string.android_update) { _, _ -> startUpdate(release) }
            .setNegativeButton(R.string.android_later, null)
            .show()
    }

    private fun startUpdate(release: Updater.Release) {
        if (!packageManager.canRequestPackageInstalls()) {
            // 初めての更新では「この提供元のアプリを許可」を求める。許可して戻ったら onResume で続ける
            pendingUpdate = release
            Toast.makeText(this, R.string.android_updateAllowInstall, Toast.LENGTH_LONG).show()
            try {
                startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:$packageName")))
            } catch (_: ActivityNotFoundException) {
                pendingUpdate = null
            }
            return
        }
        Toast.makeText(this, R.string.android_updateDownloading, Toast.LENGTH_SHORT).show()
        val app = applicationContext
        Thread {
            try {
                Updater.install(app, release)
            } catch (e: Exception) {
                runOnUiThread {
                    Toast.makeText(app, getString(R.string.android_updateFailed) + "\n" + (e.message ?: e.javaClass.simpleName), Toast.LENGTH_LONG).show()
                }
            }
        }.start()
    }

    private fun dp(v: Int) = (v * resources.displayMetrics.density).toInt()

    companion object {
        private const val PREFS = "remoru"
        private const val KEY_HOST_URL = "hostUrl"
        private const val REQ_FILE = 1
        private const val KEY_UPDATE_CHECKED = "updateCheckedAt"

        /** 新しい APK を見に行く間隔（GitHub の API は認証なしで 1 時間 60 回まで） */
        private const val UPDATE_CHECK_INTERVAL_MS = 6 * 60 * 60 * 1000L
        const val ACTION_CHANGE_HOST = "io.github.itiwoja.remoru.CHANGE_HOST"
    }
}
