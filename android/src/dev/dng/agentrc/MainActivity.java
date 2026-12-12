package dev.dng.agentrc;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.SharedPreferences;
import android.net.Uri;
import android.os.Bundle;
import android.text.InputType;
import android.view.View;
import android.view.Window;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.EditText;

/**
 * A WebView around the agent-relay page. The page does everything (relay WebSocket, WebRTC
 * data channel, encryption); the app only remembers the relay and opens QR-code links.
 */
public class MainActivity extends Activity {
    private static final String PREFS = "agentrc";
    private static final String KEY_RELAY = "relay";
    private WebView web;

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
        // long press anywhere outside an input: change the relay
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
        } else {
            open(getIntent());
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        open(intent);
    }

    /** A QR link (https://relay/#t=token) or the remembered relay. */
    private void open(Intent intent) {
        Uri data = intent != null ? intent.getData() : null;
        // https from QR links; http too when opened directly (LAN tests through `adb reverse`)
        if (data != null && ("https".equals(data.getScheme()) || "http".equals(data.getScheme()))) {
            remember(data.getScheme() + "://" + data.getHost() + (data.getPort() > 0 ? ":" + data.getPort() : ""));
            web.loadUrl(data.toString());
            return;
        }
        String relay = relay();
        if (relay == null) {
            askRelay();
        } else {
            web.loadUrl(relay + "/");
        }
    }

    private String relay() {
        return getSharedPreferences(PREFS, MODE_PRIVATE).getString(KEY_RELAY, null);
    }

    private void remember(String relay) {
        SharedPreferences.Editor e = getSharedPreferences(PREFS, MODE_PRIVATE).edit();
        e.putString(KEY_RELAY, relay.replaceAll("/+$", ""));
        e.apply();
    }

    /** Ask for the relay address, or a whole link from /rc (with #t=...). */
    private void askRelay() {
        final EditText input = new EditText(this);
        input.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        input.setHint("https://rc.example.com  (hoặc dán cả link /rc)");
        String current = relay();
        if (current != null) input.setText(current);
        new AlertDialog.Builder(this)
            .setTitle("Relay của agent")
            .setView(input)
            .setPositiveButton("Mở", (d, w) -> {
                String v = input.getText().toString().trim();
                if (!v.startsWith("http")) v = "https://" + v;
                Uri u = Uri.parse(v);
                remember(u.getScheme() + "://" + u.getAuthority());
                web.loadUrl(v.contains("#t=") ? v : relay() + "/");
            })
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
        if (web.canGoBack()) web.goBack();
        else super.onBackPressed();
    }
}
