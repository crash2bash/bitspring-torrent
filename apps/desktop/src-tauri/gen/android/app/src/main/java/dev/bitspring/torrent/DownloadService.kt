package dev.bitspring.torrent

import android.Manifest
import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.ActivityCompat
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import java.lang.ref.WeakReference

/**
 * Keeps the app at work while it is not on screen: Android stops an app it cannot see
 * before long, and the downloads with it, unless a service of it says, in a notification,
 * that it is doing something. The engine (src-tauri/src/background.rs) starts it while a
 * torrent downloads, and while one seeds if that is wanted, and stops it when nothing is
 * left to do; it says what to show, in the words of the interface.
 *
 * The processor is kept awake while it runs (a partial wake lock): with the screen off a
 * phone otherwise sleeps between the moments it is woken, and the peers give up on it.
 */
class DownloadService : Service() {
  companion object {
    private const val TAG = "BitSpringTorrent"
    private const val CHANNEL = "downloads"
    private const val NOTIFICATION = 1

    @Volatile private var running = false
    @Volatile private var title = ""
    @Volatile private var text = ""
    @Volatile private var channelName = "Downloads"
    @Volatile private var askedForNotices = false
    private var activity: WeakReference<Activity>? = null

    /** The activity on screen, for asking for what only an activity can ask for. */
    @JvmStatic
    fun attach(a: Activity) {
      activity = WeakReference(a)
    }

    /**
     * Shows the notification, starting the service if it is not running. Says whether it
     * runs: Android lets an app start one only while it is on screen (from 12 on).
     */
    @JvmStatic
    fun show(context: Context, newTitle: String, newText: String, newChannel: String): Boolean {
      title = newTitle
      text = newText
      channelName = newChannel
      askForNotices()
      if (running) {
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.notify(NOTIFICATION, notification(context))
        return true
      }
      return try {
        ContextCompat.startForegroundService(context, Intent(context, DownloadService::class.java))
        true
      } catch (e: Exception) {
        Log.w(TAG, "the service could not start: $e")
        false
      }
    }

    /** Stops the service and takes its notification away. */
    @JvmStatic
    fun hide(context: Context) {
      if (running) context.stopService(Intent(context, DownloadService::class.java))
    }

    /** Android 13 on shows an app's notifications only when it has been let to: asked once. */
    private fun askForNotices() {
      if (askedForNotices || Build.VERSION.SDK_INT < 33) return
      val a = activity?.get() ?: return
      askedForNotices = true
      if (ContextCompat.checkSelfPermission(a, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) return
      a.runOnUiThread { ActivityCompat.requestPermissions(a, arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1) }
    }

    private fun notification(context: Context): Notification {
      val manager = context.getSystemService(NotificationManager::class.java)
      if (Build.VERSION.SDK_INT >= 26) {
        manager.createNotificationChannel(NotificationChannel(CHANNEL, channelName, NotificationManager.IMPORTANCE_LOW))
      }
      val open = PendingIntent.getActivity(
        context,
        0,
        Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
      )
      return NotificationCompat.Builder(context, CHANNEL)
        .setSmallIcon(android.R.drawable.stat_sys_download)
        .setContentTitle(title)
        .setContentText(text)
        .setContentIntent(open)
        .setOngoing(true)
        .setOnlyAlertOnce(true)
        .setSilent(true)
        .setCategory(NotificationCompat.CATEGORY_PROGRESS)
        .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
        .build()
    }
  }

  private var awake: PowerManager.WakeLock? = null

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    val shown = notification(this)
    if (Build.VERSION.SDK_INT >= 29) {
      startForeground(NOTIFICATION, shown, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
    } else {
      startForeground(NOTIFICATION, shown)
    }
    running = true
    if (awake == null) {
      awake = getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "BitSpringTorrent::downloads")
        .apply { setReferenceCounted(false); acquire() }
    }
    // Not started again by Android if it is stopped: the engine starts it when there is
    // something to do, and only the engine knows.
    return START_NOT_STICKY
  }

  /** Android 15 gives a service of this kind six hours a day; when they are up it stops. */
  override fun onTimeout(startId: Int, fgsType: Int) {
    Log.i(TAG, "the day's time for working unseen is up")
    stopSelf()
  }

  override fun onDestroy() {
    running = false
    awake?.let { if (it.isHeld) it.release() }
    awake = null
    super.onDestroy()
  }

  override fun onBind(intent: Intent?): IBinder? = null
}
