package ai.mapai.mobile.ui

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties

/** Pictures of one prompt, inside its bubble. A tap opens [onOpen] at that picture. */
@Composable
fun BubbleImages(images: ImageLoader, chat: Long, turn: Int, count: Int, onOpen: (Int) -> Unit) {
    if (count == 1) {
        // One picture: show it large, keeping its shape.
        BubblePicture(images, TurnImage(chat, turn, 0), Modifier.width(220.dp).heightIn(max = 300.dp), fit = true) { onOpen(0) }
        return
    }
    Row(
        Modifier.horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        repeat(count) { index ->
            BubblePicture(images, TurnImage(chat, turn, index), Modifier.size(88.dp), fit = false) { onOpen(index) }
        }
    }
}

@Composable
private fun BubblePicture(images: ImageLoader, image: TurnImage, modifier: Modifier, fit: Boolean, onClick: () -> Unit) {
    val p = MapAi.colors
    val shape = RoundedCornerShape(12.dp)
    when (val picture = images.turnImage(image, ImageLoader.BUBBLE_PX)) {
        is Picture.Ready -> {
            val bitmap = picture.bitmap
            val sized = if (fit) modifier.aspectRatio(bitmap.width.toFloat() / bitmap.height) else modifier
            Image(
                bitmap.asImageBitmap(),
                contentDescription = "Ảnh ${image.index + 1}",
                contentScale = if (fit) ContentScale.Fit else ContentScale.Crop,
                modifier = sized.clip(shape).clickable(onClick = onClick),
            )
        }
        else -> Box(
            (if (fit) modifier.size(160.dp) else modifier)
                .clip(shape)
                .background(p.card)
                .clickable(enabled = picture is Picture.Failed) { (picture as? Picture.Failed)?.retry?.invoke() },
            contentAlignment = Alignment.Center,
        ) {
            if (picture is Picture.Failed) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    Icon(Icons.Filled.Refresh, null, tint = p.faint, modifier = Modifier.size(18.dp))
                    Text("Tải lại", style = MaterialTheme.typography.labelSmall, color = p.faint)
                }
            } else {
                CircularProgressIndicator(Modifier.size(18.dp), color = p.faint, strokeWidth = 2.dp)
            }
        }
    }
}

/** Full-screen pictures of one prompt: swipe between them, pinch or double-tap to zoom. */
@Composable
fun ImageViewer(images: ImageLoader, chat: Long, turn: Int, count: Int, start: Int, onClose: () -> Unit) {
    Dialog(
        onDismissRequest = onClose,
        properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
    ) {
        val pager = rememberPagerState(initialPage = start.coerceIn(0, count - 1)) { count }
        var zoomed by remember { mutableStateOf(false) }
        Box(Modifier.fillMaxSize().background(Color.Black)) {
            HorizontalPager(
                state = pager,
                // While zoomed, a drag pans the picture instead of changing page.
                userScrollEnabled = !zoomed,
                beyondViewportPageCount = 1,
                modifier = Modifier.fillMaxSize(),
            ) { page ->
                ZoomablePicture(
                    images,
                    TurnImage(chat, turn, page),
                    active = page == pager.currentPage,
                    onZoomed = { if (page == pager.currentPage) zoomed = it },
                )
            }
            Row(
                Modifier.align(Alignment.TopCenter).statusBarsPadding().padding(horizontal = 8.dp, vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                IconButton(
                    onClick = onClose,
                    modifier = Modifier.background(Color(0x66000000), CircleShape),
                ) { Icon(Icons.Filled.Close, "Đóng", tint = Color.White) }
                if (count > 1) {
                    Text(
                        "${pager.currentPage + 1}/$count",
                        color = Color.White,
                        style = MaterialTheme.typography.labelLarge,
                        modifier = Modifier
                            .padding(start = 8.dp)
                            .background(Color(0x66000000), RoundedCornerShape(10.dp))
                            .padding(horizontal = 10.dp, vertical = 4.dp),
                    )
                }
            }
        }
    }
}

@Composable
@OptIn(ExperimentalFoundationApi::class)
private fun ZoomablePicture(images: ImageLoader, image: TurnImage, active: Boolean, onZoomed: (Boolean) -> Unit) {
    var scale by remember(image) { mutableFloatStateOf(1f) }
    var offset by remember(image) { mutableStateOf(Offset.Zero) }
    var size by remember { mutableStateOf(IntSize.Zero) }
    // Leaving a page resets its zoom, so swiping back shows it whole.
    LaunchedEffect(active) {
        if (!active) {
            scale = 1f
            offset = Offset.Zero
        }
    }
    fun clamp(value: Offset, zoom: Float): Offset {
        val maxX = size.width * (zoom - 1) / 2
        val maxY = size.height * (zoom - 1) / 2
        return Offset(value.x.coerceIn(-maxX, maxX), value.y.coerceIn(-maxY, maxY))
    }
    fun zoomTo(value: Float, pan: Offset = offset) {
        scale = value.coerceIn(1f, MAX_ZOOM)
        offset = clamp(pan, scale)
        onZoomed(scale > 1.01f)
    }
    val transform = rememberTransformableState { zoom, pan, _ -> zoomTo(scale * zoom, offset + pan) }
    Box(
        Modifier
            .fillMaxSize()
            .onSizeChanged { size = it }
            .pointerInput(image) {
                detectTapGestures(onDoubleTap = { tap ->
                    if (scale > 1.01f) {
                        zoomTo(1f, Offset.Zero)
                    } else {
                        // Zoom in around the tapped point.
                        val center = Offset(size.width / 2f, size.height / 2f)
                        zoomTo(DOUBLE_TAP_ZOOM, (center - tap) * (DOUBLE_TAP_ZOOM - 1))
                    }
                })
            }
            // Pan only while zoomed, so a plain swipe still moves the pager.
            .transformable(transform, canPan = { scale > 1.01f }),
        contentAlignment = Alignment.Center,
    ) {
        when (val picture = images.turnImage(image, ImageLoader.FULL_PX)) {
            is Picture.Ready -> Image(
                picture.bitmap.asImageBitmap(),
                contentDescription = "Ảnh ${image.index + 1}",
                contentScale = ContentScale.Fit,
                modifier = Modifier.fillMaxSize().graphicsLayer {
                    scaleX = scale
                    scaleY = scale
                    translationX = offset.x
                    translationY = offset.y
                },
            )
            is Picture.Failed -> Column(
                Modifier.clip(RoundedCornerShape(12.dp)).clickable(onClick = picture.retry).padding(16.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Icon(Icons.Filled.Refresh, null, tint = Color.White)
                Text("Không tải được ảnh. Chạm để thử lại.", color = Color.White)
            }
            Picture.Loading -> CircularProgressIndicator(color = Color.White, strokeWidth = 2.dp)
        }
    }
}

private const val MAX_ZOOM = 5f
private const val DOUBLE_TAP_ZOOM = 2.5f
