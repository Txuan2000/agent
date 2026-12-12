package dev.dng.agentrc;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Bundle;
import android.text.InputType;
import android.view.View;
import android.view.Window;
import android.webkit.JavascriptInterface;
import android.webkit.PermissionRequest;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.EditText;

/**
 * A WebView around the agent-relay page. The page does everything (relay WebSocket, WebRTC
 * data channel, encryption); the app remembers the relay, opens QR-code links and scans QR codes
 * itself (assets/scan.html: camera + BarcodeDetector or jsQR).
 */
public class MainActivity extends Activity {
    private static final String PREFS = "agentrc";
    private static final String KEY_RELAY = "relay";
    private static final int CAMERA_REQUEST = 1;
    private WebView web;
    private WebView scanner;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        requestWindowFeature(Window.FEATURE_NO_TITLE);
        web = new WebView(this);
        WebSettings s = web.getSettings();
        s.setJavaScriptEnabled(true);
        s.setDomStorageEnabled(true); // the page keeps the session token in localStorage
        s.setAllowFileAccess(false);
        s.setAllowContentAccess(false);
        web.setWebChromeClient(new WebChromeClient());
        web.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest req) {
                // stay on the relay; anything else opens in the browser
                Uri u = req.getUrl();
                String relay = relay();
                if (relay != null && u.toString().startsWith(relay)) return false;
                startActivity(new Intent(Intent.ACTION_VIEW, u));
                return true;
            }
        });
        // the page shows a "scan" button when it finds this bridge; it can only start the scanner
        web.addJavascriptInterface(new Object() {
            @JavascriptInterface
            public void scan() {
                runOnUiThread(MainActivity.this::startScan);
            }
        }, "AgentApp");
        // long press anywhere outside an input: relay address / scan
        web.setOnLongClickListener(new View.OnLongClickListener() {
            @Override
            public boolean onLongClick(View v) {
                WebView.HitTestResult h = web.getHitTestResult();
                if (h.getType() == WebView.HitTestResult.EDIT_TEXT_TYPE) return false;
                askRelay();
                return true;
            }
        });
        setContentView(web);
        if (state != null) {
            web.restoreState(state);
        } else if (!open(getIntent())) {
            startScan(); // first run: nothing to open yet, scan the code shown by /rc
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        open(intent);
    }

    /** A QR link (https://relay/#t=token), or the remembered relay; false when there is neither. */
    private boolean open(Intent intent) {
        Uri data = intent != null ? intent.getData() : null;
        // https from QR links; http too when opened directly (LAN relays)
        if (data != null && ("https".equals(data.getScheme()) || "http".equals(data.getScheme()))) {
            openLink(data.toString());
            return true;
        }
        String relay = relay();
        if (relay == null) return false;
        web.loadUrl(relay + "/");
        return true;
    }

    private void openLink(String link) {
        Uri u = Uri.parse(link);
        String origin = u.getScheme() + "://" + u.getAuthority();
        remember(origin);
        String current = web.getUrl();
        String token = u.getFragment() != null && u.getFragment().startsWith("t=") ? u.getFragment().substring(2) : "";
        // same page, new #t=: a fragment change does not reload it, so hand the page the token
        if (current != null && current.startsWith(origin + "/") && token.matches("[0-9a-f]{16,128}")) {
            // the page's hashchange handler switches token (or resumes the session this code paired)
            web.evaluateJavascript("location.hash='t=" + token + "'", null);
            return;
        }
        web.loadUrl(link);
    }

    private String relay() {
        return getSharedPreferences(PREFS, MODE_PRIVATE).getString(KEY_RELAY, null);
    }

    private void remember(String relay) {
        SharedPreferences.Editor e = getSharedPreferences(PREFS, MODE_PRIVATE).edit();
        e.putString(KEY_RELAY, relay.replaceAll("/+$", ""));
        e.apply();
    }

    // ---------- QR scanning ----------

    private void startScan() {
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[] {Manifest.permission.CAMERA}, CAMERA_REQUEST);
            return;
        }
        scanner = new WebView(this);
        WebSettings s = scanner.getSettings();
        s.setJavaScriptEnabled(true);
        s.setMediaPlaybackRequiresUserGesture(false);
        scanner.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onPermissionRequest(PermissionRequest request) {
                // only the bundled scanner page ever gets the camera
                if ("file".equals(request.getOrigin().getScheme())) request.grant(request.getResources());
                else request.deny();
            }
        });
        scanner.addJavascriptInterface(new Object() {
            @JavascriptInterface
            public void onScan(String link) {
                runOnUiThread(() -> {
                    closeScanner();
                    openLink(link);
                });
            }

            @JavascriptInterface
            public void onCancel() {
                runOnUiThread(() -> {
                    closeScanner();
                    if (relay() == null) askRelay();
                });
            }
        }, "AndroidScan");
        setContentView(scanner);
        scanner.loadUrl("file:///android_asset/scan.html");
    }

    private void closeScanner() {
        if (scanner == null) return;
        setContentView(web);
        scanner.destroy();
        scanner = null;
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(code, permissions, results);
        if (code != CAMERA_REQUEST) return;
        if (results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED) startScan();
        else askRelay(); // no camera: type or paste the link instead
    }

    /** Ask for the relay address, or a whole link from /rc (with #t=...); or scan instead. */
    private void askRelay() {
        final EditText input = new EditText(this);
        input.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        input.setHint("https://relay.example.com  (hoặc dán cả link /rc)");
        String current = relay();
        if (current != null) input.setText(current);
        new AlertDialog.Builder(this)
            .setTitle("Relay của agent")
            .setView(input)
            .setPositiveButton("Mở", (d, w) -> {
                String v = input.getText().toString().trim();
                if (v.isEmpty()) return;
                if (!v.startsWith("http")) v = "https://" + v;
                Uri u = Uri.parse(v);
                remember(u.getScheme() + "://" + u.getAuthority());
                web.loadUrl(v.contains("#t=") ? v : relay() + "/");
            })
            .setNeutralButton("Quét QR", (d, w) -> startScan())
            .setNegativeButton("Hủy", null)
            .show();
    }

    @Override
    protected void onSaveInstanceState(Bundle out) {
        super.onSaveInstanceState(out);
        web.saveState(out);
    }

    @Override
    public void onBackPressed() {
        if (scanner != null) {
            closeScanner();
            return;
        }
        if (web.canGoBack()) web.goBack();
        else super.onBackPressed();
    }
}
