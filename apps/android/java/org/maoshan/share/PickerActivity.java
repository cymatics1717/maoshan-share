package org.maoshan.share;

import android.app.Activity;
import android.content.ContentResolver;
import android.content.Intent;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.hardware.display.DisplayManager;
import android.media.Image;
import android.media.ImageReader;
import android.media.projection.MediaProjection;
import android.media.projection.MediaProjectionManager;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.os.storage.StorageManager;
import android.os.storage.StorageVolume;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.util.DisplayMetrics;
import android.view.Surface;
import android.view.WindowManager;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * System picker host launched from the Rust UI via JNI.
 * Modes (intent extra "mode"):
 *   files       ACTION_OPEN_DOCUMENT (multi), copies picks to cache
 *   folder      ACTION_OPEN_DOCUMENT_TREE, copies tree to cache
 *   dir         ACTION_OPEN_DOCUMENT_TREE, reports real path (primary/volume)
 *   screenshot  MediaProjection consent + one-shot screen capture to PNG
 * Results are written as JSON to files/maoshan-share/picked_result.json
 * (atomic tmp+rename); the Rust side polls for that file.
 */
public class PickerActivity extends Activity {
    private static final int REQ_FILES = 1001;
    private static final int REQ_TREE = 1002;
    private static final int REQ_SHOT = 1003;

    private String mode = "files";
    private boolean resultWritten = false;
    private MediaProjection projection;
    private android.hardware.display.VirtualDisplay virtualDisplay;
    private ImageReader imageReader;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent intent = getIntent();
        if (intent != null && intent.getStringExtra("mode") != null) {
            mode = intent.getStringExtra("mode");
        }
        try {
            if ("files".equals(mode)) {
                Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                i.setType("*/*");
                i.addCategory(Intent.CATEGORY_OPENABLE);
                i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
                startActivityForResult(i, REQ_FILES);
            } else if ("folder".equals(mode) || "dir".equals(mode)) {
                Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
                startActivityForResult(i, REQ_TREE);
            } else if ("screenshot".equals(mode)) {
                MediaProjectionManager mpm =
                        (MediaProjectionManager) getSystemService(MEDIA_PROJECTION_SERVICE);
                // Entire-screen config (API 34+) skips the single-app
                // chooser, which would bring our task forward and
                // recreate the NativeActivity mid-capture.
                Intent consent;
                if (Build.VERSION.SDK_INT >= 34) {
                    consent = mpm.createScreenCaptureIntent(
                            android.media.projection.MediaProjectionConfig
                                    .createConfigForDefaultDisplay());
                } else {
                    consent = mpm.createScreenCaptureIntent();
                }
                startActivityForResult(consent, REQ_SHOT);
            } else {
                writeError("未知选择模式");
                finish();
            }
        } catch (Exception e) {
            writeError(msg(e));
            finish();
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        try {
            if (resultCode != RESULT_OK || data == null) {
                writeCancelled();
                finish();
                return;
            }
            if (requestCode == REQ_FILES) {
                List<Uri> uris = new ArrayList<>();
                if (data.getClipData() != null) {
                    for (int i = 0; i < data.getClipData().getItemCount(); i++) {
                        uris.add(data.getClipData().getItemAt(i).getUri());
                    }
                } else if (data.getData() != null) {
                    uris.add(data.getData());
                }
                JSONArray items = new JSONArray();
                for (Uri uri : uris) {
                    items.put(copyDocument(uri));
                }
                writeResult("files", items);
                finish();
            } else if (requestCode == REQ_TREE && data.getData() != null) {
                Uri tree = data.getData();
                if ("dir".equals(mode)) {
                    writeDirResult(treeToRealPath(tree));
                } else {
                    JSONArray items = new JSONArray();
                    items.put(copyTree(tree));
                    writeResult("folder", items);
                }
                finish();
            } else if (requestCode == REQ_SHOT) {
                final int rc = resultCode;
                final Intent shotData = data;
                new Thread(() -> {
                    try {
                        File png = captureScreenshot(rc, shotData);
                        JSONArray items = new JSONArray();
                        JSONObject item = new JSONObject();
                        item.put("path", png.getAbsolutePath());
                        item.put("name", png.getName());
                        item.put("size", png.length());
                        items.put(item);
                        writeResult("screenshot", items);
                    } catch (Exception e) {
                        writeError(msg(e));
                    } finally {
                        cleanupShot();
                        runOnUiThread(this::finish);
                    }
                }).start();
            }
        } catch (Exception e) {
            writeError(msg(e));
            finish();
        }
    }

    @Override
    protected void onDestroy() {
        if (!resultWritten) {
            try {
                writeCancelled();
            } catch (Exception ignored) {
            }
        }
        cleanupShot();
        super.onDestroy();
    }

    // ---------- file / folder copy ----------

    private File pickedDir() {
        File dir = new File(getCacheDir(), "picked");
        dir.mkdirs();
        return dir;
    }

    private JSONObject copyDocument(Uri uri) throws Exception {
        String name = "file";
        long size = 0;
        Cursor c = getContentResolver().query(
                uri, new String[]{OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE},
                null, null, null);
        if (c != null) {
            if (c.moveToFirst()) {
                String n = c.getString(0);
                if (n != null && !n.isEmpty()) name = n;
                size = c.getLong(1);
            }
            c.close();
        }
        File out = uniqueFile(pickedDir(), sanitize(name));
        long copied = copyStream(getContentResolver().openInputStream(uri), out);
        if (size <= 0) size = copied;
        JSONObject item = new JSONObject();
        item.put("path", out.getAbsolutePath());
        item.put("name", out.getName());
        item.put("size", size);
        return item;
    }

    private JSONObject copyTree(Uri treeUri) throws Exception {
        String treeId = DocumentsContract.getTreeDocumentId(treeUri);
        String rootName = sanitize(lastSegment(treeId));
        if (rootName.isEmpty()) rootName = "folder";
        File root = new File(pickedDir(), rootName);
        root = uniqueDir(root);
        root.mkdirs();
        long[] total = {0};
        walkTree(treeUri, treeId, root, total);
        JSONObject item = new JSONObject();
        item.put("path", root.getAbsolutePath());
        item.put("name", root.getName());
        item.put("size", total[0]);
        return item;
    }

    private void walkTree(Uri treeUri, String docId, File destDir, long[] total) throws Exception {
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, docId);
        String[] cols = {
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                DocumentsContract.Document.COLUMN_MIME_TYPE
        };
        Cursor c = getContentResolver().query(children, cols, null, null, null);
        if (c == null) return;
        try {
            while (c.moveToNext()) {
                String id = c.getString(0);
                String name = sanitize(c.getString(1));
                String mime = c.getString(2);
                if (id == null || name.isEmpty()) continue;
                Uri doc = DocumentsContract.buildDocumentUriUsingTree(treeUri, id);
                if (DocumentsContract.Document.MIME_TYPE_DIR.equals(mime)) {
                    File sub = uniqueDir(new File(destDir, name));
                    sub.mkdirs();
                    walkTree(treeUri, id, sub, total);
                } else {
                    File out = uniqueFile(destDir, name);
                    total[0] += copyStream(getContentResolver().openInputStream(doc), out);
                }
            }
        } finally {
            c.close();
        }
    }

    // ---------- dir mode: tree URI -> real path ----------

    private String treeToRealPath(Uri treeUri) throws Exception {
        String docId = DocumentsContract.getTreeDocumentId(treeUri);
        int colon = docId.indexOf(':');
        String volume = colon >= 0 ? docId.substring(0, colon) : "";
        String rel = colon >= 0 ? docId.substring(colon + 1) : docId;
        File base = null;
        if ("primary".equals(volume)) {
            base = Environment.getExternalStorageDirectory();
        } else if (Build.VERSION.SDK_INT >= 30) {
            StorageManager sm = (StorageManager) getSystemService(STORAGE_SERVICE);
            for (StorageVolume v : sm.getStorageVolumes()) {
                if (volume.equals(v.getUuid())) {
                    base = v.getDirectory();
                    break;
                }
            }
        }
        if (base == null) throw new Exception("仅支持选择内置存储或 SD 卡目录");
        File f = rel.isEmpty() ? base : new File(base, rel);
        return f.getAbsolutePath();
    }

    // ---------- screenshot (MediaProjection) ----------

    private File captureScreenshot(int resultCode, Intent data) throws Exception {
        CountDownLatch fgsLatch = new CountDownLatch(1);
        ScreenshotService.startedLatch = fgsLatch;
        Intent svc = new Intent(this, ScreenshotService.class);
        if (Build.VERSION.SDK_INT >= 26) {
            startForegroundService(svc);
        } else {
            startService(svc);
        }
        // createVirtualDisplay requires the service to be foreground first.
        fgsLatch.await(3, TimeUnit.SECONDS);

        MediaProjectionManager mpm =
                (MediaProjectionManager) getSystemService(MEDIA_PROJECTION_SERVICE);
        projection = mpm.getMediaProjection(resultCode, data);
        projection.registerCallback(new MediaProjection.Callback() {
            @Override public void onStop() { }
        }, new Handler(Looper.getMainLooper()));

        DisplayMetrics dm = new DisplayMetrics();
        ((WindowManager) getSystemService(WINDOW_SERVICE))
                .getDefaultDisplay().getRealMetrics(dm);
        final int w = dm.widthPixels;
        final int h = dm.heightPixels;
        imageReader = ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, 2);
        final CountDownLatch imgLatch = new CountDownLatch(1);
        final Image[]latest = new Image[1];
        imageReader.setOnImageAvailableListener(reader -> {
            try {
                latest[0] = reader.acquireLatestImage();
            } catch (Exception ignored) {
            } finally {
                imgLatch.countDown();
            }
        }, new Handler(Looper.getMainLooper()));
        Surface surface = imageReader.getSurface();
        virtualDisplay = projection.createVirtualDisplay(
                "maoshan-shot", w, h, dm.densityDpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, surface, null, null);
        if (!imgLatch.await(8, TimeUnit.SECONDS) || latest[0] == null) {
            throw new Exception("截屏超时，未收到画面");
        }
        Bitmap bmp = imageToBitmap(latest[0]);
        try { latest[0].close(); } catch (Exception ignored) { }
        File out = new File(pickedDir(), "screenshot_" + System.currentTimeMillis() + ".png");
        try (FileOutputStream fos = new FileOutputStream(out)) {
            bmp.compress(Bitmap.CompressFormat.PNG, 100, fos);
        }
        bmp.recycle();
        return out;
    }

    private Bitmap imageToBitmap(Image img) {
        Image.Plane plane = img.getPlanes()[0];
        ByteBuffer buf = plane.getBuffer();
        int stride = plane.getRowStride();
        int pixelStride = plane.getPixelStride();
        int w = img.getWidth();
        int h = img.getHeight();
        ByteBuffer packed = ByteBuffer.allocate(w * h * pixelStride);
        byte[] row = new byte[stride];
        for (int y = 0; y < h; y++) {
            buf.position(y * stride);
            int n = Math.min(w * pixelStride, buf.remaining());
            buf.get(row, 0, n);
            packed.put(row, 0, w * pixelStride);
        }
        packed.rewind();
        Bitmap bmp = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
        bmp.copyPixelsFromBuffer(packed);
        return bmp;
    }

    private void cleanupShot() {
        try { if (virtualDisplay != null) virtualDisplay.release(); } catch (Exception ignored) { }
        virtualDisplay = null;
        try { if (imageReader != null) imageReader.close(); } catch (Exception ignored) { }
        imageReader = null;
        try { if (projection != null) projection.stop(); } catch (Exception ignored) { }
        projection = null;
        try { stopService(new Intent(this, ScreenshotService.class)); } catch (Exception ignored) { }
    }

    // ---------- result file ----------

    private void writeResult(String resultMode, JSONArray items) throws Exception {
        JSONObject obj = new JSONObject();
        obj.put("mode", resultMode);
        obj.put("items", items);
        writeResultFile(obj);
    }

    private void writeDirResult(String path) throws Exception {
        JSONObject obj = new JSONObject();
        obj.put("mode", "dir");
        obj.put("path", path);
        writeResultFile(obj);
    }

    private void writeCancelled() throws Exception {
        JSONObject obj = new JSONObject();
        obj.put("mode", "cancelled");
        obj.put("message", "已取消选择");
        writeResultFile(obj);
    }

    private void writeError(String message) {
        try {
            JSONObject obj = new JSONObject();
            obj.put("mode", "error");
            obj.put("message", message);
            writeResultFile(obj);
        } catch (Exception ignored) {
        }
    }

    private void writeResultFile(JSONObject obj) throws Exception {
        File dir = new File(getFilesDir(), "maoshan-share");
        dir.mkdirs();
        File tmp = new File(dir, "picked_result.json.tmp");
        File out = new File(dir, "picked_result.json");
        try (FileOutputStream fos = new FileOutputStream(tmp)) {
            fos.write(obj.toString().getBytes("UTF-8"));
        }
        if (out.exists()) out.delete();
        tmp.renameTo(out);
        resultWritten = true;
    }

    // ---------- helpers ----------

    private long copyStream(InputStream in, File out) throws Exception {
        if (in == null) throw new Exception("无法打开所选文件");
        long total = 0;
        try (InputStream is = in; OutputStream os = new FileOutputStream(out)) {
            byte[] buf = new byte[8192];
            int n;
            while ((n = is.read(buf)) > 0) {
                os.write(buf, 0, n);
                total += n;
            }
        }
        return total;
    }

    private static String sanitize(String name) {
        if (name == null) return "";
        String s = name.replaceAll("[\\\\/:*?\"<>|]", "_").trim();
        while (s.startsWith(".")) s = s.substring(1);
        return s.trim();
    }

    private static String lastSegment(String docId) {
        if (docId == null) return "";
        int slash = docId.lastIndexOf('/');
        String last = slash >= 0 ? docId.substring(slash + 1) : docId;
        int colon = last.lastIndexOf(':');
        return colon >= 0 ? last.substring(colon + 1) : last;
    }

    private static File uniqueFile(File dir, String name) {
        File f = new File(dir, name);
        if (!f.exists()) return f;
        String base = name;
        String ext = "";
        int dot = name.lastIndexOf('.');
        if (dot > 0) {
            base = name.substring(0, dot);
            ext = name.substring(dot);
        }
        for (int i = 1; ; i++) {
            File cand = new File(dir, base + "_" + i + ext);
            if (!cand.exists()) return cand;
        }
    }

    private static File uniqueDir(File want) {
        if (!want.exists()) return want;
        for (int i = 1; ; i++) {
            File cand = new File(want.getParent(), want.getName() + "_" + i);
            if (!cand.exists()) return cand;
        }
    }

    private static String msg(Exception e) {
        String m = e.getMessage();
        return m == null || m.isEmpty() ? e.toString() : m;
    }
}
