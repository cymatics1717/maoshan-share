package org.maoshan.share;

import android.content.Context;
import android.os.Handler;
import android.os.Looper;
import android.widget.Toast;

/**
 * Shows a text Toast on the main thread. The Rust UI thread has no
 * Java Looper, so Toast.makeText there throws ("Can't toast on a
 * thread that has not called Looper.prepare()"); post to the main
 * thread's Handler instead.
 */
public class ToastHelper {
    public static void showText(final Context ctx, final String msg) {
        new Handler(Looper.getMainLooper()).post(new Runnable() {
            @Override
            public void run() {
                Toast.makeText(ctx.getApplicationContext(), msg,
                        Toast.LENGTH_SHORT).show();
            }
        });
    }
}
