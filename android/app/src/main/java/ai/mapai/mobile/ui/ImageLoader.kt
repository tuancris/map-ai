package ai.mapai.mobile.ui

import android.content.Context
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.net.Uri
import android.util.Base64
import android.util.LruCache
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer

/** A picture attached to a turn on the computer. [turn] counts from the start of the chat. */
data class TurnImage(val chat: Long, val turn: Int, val index: Int)

/** Loading state of a [TurnImage]. [retry] asks the computer again after a failure. */
sealed interface Picture {
    data object Loading : Picture
    data class Ready(val bitmap: Bitmap) : Picture
    data class Failed(val retry: () -> Unit) : Picture
}

/**
 * Decodes pictures off the main thread: picked photos (thumbnails and upload
 * JPEGs) and turn pictures downloaded from the computer on demand.
 */
class ImageLoader(
    private val context: Context,
    /** Base64 bytes of a turn picture, or null when it cannot be fetched now. */
    private val download: suspend (chat: Long, turn: Int, index: Int) -> String?,
) {

    private val thumbnails = LruCache<Uri, Bitmap>(24)

    /** Downloaded bytes, so the full view and thumbnails share one transfer. */
    private val downloads = object : LruCache<TurnImage, ByteArray>(DOWNLOAD_CACHE_BYTES) {
        override fun sizeOf(key: TurnImage, value: ByteArray) = value.size
    }

    /** Decoded bitmaps keyed by picture and size, measured in bytes. */
    private val bitmaps = object : LruCache<Pair<TurnImage, Int>, Bitmap>(BITMAP_CACHE_BYTES) {
        override fun sizeOf(key: Pair<TurnImage, Int>, value: Bitmap) = value.allocationByteCount
    }

    @Composable
    fun thumbnail(uri: Uri): Bitmap? {
        val bitmap by produceState(thumbnails.get(uri), uri) {
            if (value == null) {
                value = withContext(Dispatchers.IO) {
                    runCatching { decode(ImageDecoder.createSource(context.contentResolver, uri), THUMBNAIL_PX) }
                        .getOrNull()?.also { thumbnails.put(uri, it) }
                }
            }
        }
        return bitmap
    }

    /** A turn picture no larger than [maxPx] on its long side. */
    @Composable
    fun turnImage(image: TurnImage, maxPx: Int): Picture {
        var attempt by remember(image, maxPx) { mutableIntStateOf(0) }
        val state = remember(image, maxPx) {
            mutableStateOf(bitmaps.get(image to maxPx)?.let(Picture::Ready) ?: Picture.Loading)
        }
        LaunchedEffect(image, maxPx, attempt) {
            if (state.value is Picture.Ready) return@LaunchedEffect
            state.value = Picture.Loading
            state.value = load(image, maxPx)?.let(Picture::Ready) ?: Picture.Failed { attempt++ }
        }
        return state.value
    }

    private suspend fun load(image: TurnImage, maxPx: Int): Bitmap? {
        bitmaps.get(image to maxPx)?.let { return it }
        val bytes = downloads.get(image) ?: run {
            val data = download(image.chat, image.turn, image.index) ?: return null
            withContext(Dispatchers.Default) { runCatching { Base64.decode(data, Base64.DEFAULT) }.getOrNull() }
                ?.also { downloads.put(image, it) }
                ?: return null
        }
        return withContext(Dispatchers.Default) {
            runCatching { decode(ImageDecoder.createSource(ByteBuffer.wrap(bytes)), maxPx) }.getOrNull()
        }?.also { bitmaps.put(image to maxPx, it) }
    }

    /** Base64 JPEG no larger than the desktop keeps (2048 px), ready to send. */
    suspend fun encode(uri: Uri): String = withContext(Dispatchers.Default) {
        val bitmap = decode(ImageDecoder.createSource(context.contentResolver, uri), UPLOAD_PX)
        val bytes = ByteArrayOutputStream().use { out ->
            bitmap.compress(Bitmap.CompressFormat.JPEG, 85, out)
            out.toByteArray()
        }
        Base64.encodeToString(bytes, Base64.NO_WRAP)
    }

    private fun decode(source: ImageDecoder.Source, maxPx: Int): Bitmap =
        ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
            val (w, h) = info.size.width to info.size.height
            val scale = minOf(1f, maxPx.toFloat() / maxOf(w, h))
            decoder.setTargetSize((w * scale).toInt().coerceAtLeast(1), (h * scale).toInt().coerceAtLeast(1))
            decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        }

    companion object {
        private const val THUMBNAIL_PX = 192
        private const val UPLOAD_PX = 2048
        /** Long side of a picture shown inside a message bubble. */
        const val BUBBLE_PX = 640
        /** Long side in the full-screen viewer: everything the computer keeps. */
        const val FULL_PX = 2048
        private const val DOWNLOAD_CACHE_BYTES = 24 shl 20
        private const val BITMAP_CACHE_BYTES = 48 shl 20
    }
}
