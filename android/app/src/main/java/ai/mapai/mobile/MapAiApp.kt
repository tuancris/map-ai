package ai.mapai.mobile

import ai.mapai.mobile.data.Connection
import ai.mapai.mobile.data.Pairing
import ai.mapai.mobile.data.PairingStore
import android.app.Activity
import android.app.Application
import android.os.Bundle
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Owns the single connection so it survives screen changes and rotation. */
class MapAiApp : Application() {

    val connection by lazy { Connection(MainScope()) }
    private val store by lazy { PairingStore(this) }

    private val _pairing = MutableStateFlow<Pairing?>(null)
    val pairing: StateFlow<Pairing?> = _pairing.asStateFlow()

    /** True while one of our activities is visible. */
    var inForeground = false
        private set

    override fun onCreate() {
        super.onCreate()
        Notifications.createChannels(this)
        store.load()?.let(::usePairing)
        registerActivityLifecycleCallbacks(object : ActivityLifecycleCallbacks {
            private var started = 0
            override fun onActivityStarted(activity: Activity) {
                started++
                inForeground = true
                connection.wake()
            }
            override fun onActivityStopped(activity: Activity) {
                started--
                inForeground = started > 0
            }
            override fun onActivityCreated(activity: Activity, state: Bundle?) = Unit
            override fun onActivityResumed(activity: Activity) = Unit
            override fun onActivityPaused(activity: Activity) = Unit
            override fun onActivitySaveInstanceState(activity: Activity, state: Bundle) = Unit
            override fun onActivityDestroyed(activity: Activity) = Unit
        })
    }

    fun pair(pairing: Pairing) {
        store.save(pairing)
        usePairing(pairing)
    }

    fun unpair() {
        store.clear()
        _pairing.value = null
        connection.disconnect()
    }

    private fun usePairing(pairing: Pairing) {
        _pairing.value = pairing
        connection.connect(pairing)
    }
}
