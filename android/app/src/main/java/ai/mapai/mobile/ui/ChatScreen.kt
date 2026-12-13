package ai.mapai.mobile.ui

import ai.mapai.mobile.data.ChatSummary
import ai.mapai.mobile.data.ChatAccount
import ai.mapai.mobile.data.ChatView
import ai.mapai.mobile.data.FileChange
import ai.mapai.mobile.data.Phase
import ai.mapai.mobile.data.Turn
import android.net.Uri
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

private const val MAX_IMAGES = 6

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChatScreen(
    summary: ChatSummary?,
    chat: ChatView?,
    phase: Phase,
    snackbar: SnackbarHostState,
    images: ImageLoader,
    onBack: () -> Unit,
    onSend: (text: String, images: List<Uri>, done: (sent: Boolean) -> Unit) -> Unit,
    onStop: () -> Unit,
    onUnqueue: (Int) -> Unit,
    onSendNow: (Int, String) -> Unit,
    onLoadOlder: () -> Unit,
    configuringChat: Boolean,
    onChooseAccount: (ChatAccount) -> Unit,
    onChooseModel: (ChatAccount, String) -> Unit,
    onRefreshModels: (ChatAccount) -> Unit,
) {
    BackHandler(onBack = onBack)
    val p = MapAi.colors
    val running = chat?.running ?: summary?.running ?: false
    Scaffold(
        containerColor = p.canvas,
        snackbarHost = { SnackbarHost(snackbar) },
        topBar = {
            TopAppBar(
                navigationIcon = {
                    IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Quay lại") }
                },
                title = {
                    Column {
                        Text(
                            chat?.title ?: summary?.title.orEmpty(),
                            style = MaterialTheme.typography.titleMedium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        val agent = chat?.agent ?: summary?.agent
                        val folder = chat?.folder ?: summary?.folder
                        Text(
                            listOfNotNull(agent, folder).joinToString(" · "),
                            style = MaterialTheme.typography.bodySmall,
                            color = p.faint,
                            maxLines = 1,
                        )
                    }
                },
                actions = {
                    if (running) {
                        TextButton(onClick = onStop) { Text("Dừng", color = p.accent) }
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = p.canvas),
            )
        },
    ) { padding ->
        // Scaffold padding already covers the navigation bar; consume it so the
        // keyboard padding below adds only the part above it.
        Column(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding()) {
            if (phase != Phase.Online) {
                Box(Modifier.fillMaxWidth().background(p.side).padding(horizontal = 16.dp, vertical = 6.dp)) {
                    ConnectionLine(phase, null)
                }
            }
            Transcript(chat, running, images, onLoadOlder, Modifier.weight(1f))
            if (chat != null && chat.queued.isNotEmpty()) {
                Queue(chat.queued, chat.sendNowRevision, phase == Phase.Online, onUnqueue, onSendNow)
            }
            if (chat != null) {
                val settings = chat.settings
                if (settings != null) {
                    ChatOptions(
                        chat.id, settings, phase == Phase.Online && !configuringChat,
                        onChooseAccount, onChooseModel, onRefreshModels,
                    )
                } else if (phase == Phase.Online) {
                    Text(
                        "Cập nhật Map AI trên máy tính để chọn tài khoản và model.",
                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                        style = MaterialTheme.typography.bodySmall,
                        color = p.faint,
                    )
                }
            }
            Composer(
                key = chat?.id ?: summary?.id ?: 0L,
                enabled = phase == Phase.Online && (chat != null || summary != null) &&
                    !configuringChat && chat?.settings?.let { it.loading && it.model.isNotEmpty() } != true,
                running = running,
                images = images,
                onSend = onSend,
            )
        }
    }
}

@Composable
private fun Transcript(chat: ChatView?, running: Boolean, images: ImageLoader, onLoadOlder: () -> Unit, modifier: Modifier) {
    val p = MapAi.colors
    if (chat == null) {
        Box(modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            CircularProgressIndicator(color = p.accent, strokeWidth = 2.dp, modifier = Modifier.size(24.dp))
        }
        return
    }
    if (chat.turns.isEmpty()) {
        Box(modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
            Text("Nhắn cho ${chat.agent} để bắt đầu.", color = p.faint)
        }
        return
    }
    // Reversed: the newest turn sits at the bottom and stays pinned there
    // while its answer streams in, without manual scrolling.
    val state = rememberLazyListState()
    val turns = chat.turns
    /** Turn (full-history index) and picture shown full screen. */
    var viewer by remember(chat.id) { mutableStateOf<Pair<Int, Int>?>(null) }
    viewer?.let { (turn, start) ->
        val count = turns.getOrNull(turn - chat.first)?.images ?: 0
        if (count > 0) {
            ImageViewer(images, chat.id, turn, count, start, onClose = { viewer = null })
        }
    }
    LazyColumn(
        modifier.fillMaxWidth(),
        state = state,
        reverseLayout = true,
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(22.dp),
    ) {
        items(turns.size, key = { chat.first + turns.lastIndex - it }) { reversed ->
            val index = turns.lastIndex - reversed
            val turn = chat.first + index
            TurnItem(
                turns[index],
                live = running && index == turns.lastIndex,
                pictures = { BubbleImages(images, chat.id, turn, turns[index].images) { viewer = turn to it } },
            )
        }
        if (chat.first > 0) {
            item(key = "older") {
                Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                    TextButton(onClick = onLoadOlder) {
                        Icon(Icons.Filled.Refresh, null, tint = p.muted, modifier = Modifier.size(16.dp))
                        Spacer(Modifier.size(6.dp))
                        Text("Xem ${chat.first} lượt trước", color = p.muted)
                    }
                }
            }
        }
    }
}

@Composable
private fun TurnItem(turn: Turn, live: Boolean, pictures: @Composable () -> Unit) {
    val p = MapAi.colors
    val clipboard = LocalClipboardManager.current
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        // Prompt bubble, right aligned like the desktop.
        Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.CenterEnd) {
            Column(
                Modifier
                    .widthIn(max = 320.dp)
                    .background(p.bubble, RoundedCornerShape(18.dp, 18.dp, 6.dp, 18.dp))
                    .padding(horizontal = 14.dp, vertical = 10.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (turn.images > 0) pictures()
                SelectionContainer { Text(turn.prompt, style = MaterialTheme.typography.bodyLarge, color = p.ink) }
            }
        }
        if (turn.tools.isNotEmpty()) Tools(turn.tools, live)
        when {
            turn.answer.isNotBlank() -> SelectionContainer { Markdown(turn.answer) }
            live -> TypingDots(Modifier.padding(vertical = 6.dp))
        }
        if (turn.files.isNotEmpty()) Files(turn.files)
        val status = turn.status?.takeIf { it != "Đang chạy" }
        if (status != null) {
            Text(status, style = MaterialTheme.typography.bodyMedium, color = p.accent)
        }
        if (!live && turn.answer.isNotBlank()) {
            Text(
                "Sao chép",
                style = MaterialTheme.typography.labelMedium,
                color = p.faint,
                modifier = Modifier
                    .clip(RoundedCornerShape(6.dp))
                    .clickable { clipboard.setText(AnnotatedString(turn.answer)) }
                    .padding(horizontal = 6.dp, vertical = 4.dp),
            )
        }
    }
}

@Composable
private fun Tools(tools: List<String>, live: Boolean) {
    val p = MapAi.colors
    var open by rememberSaveable { mutableStateOf(false) }
    Column {
        Row(
            Modifier
                .clip(RoundedCornerShape(8.dp))
                .clickable { open = !open }
                .padding(vertical = 4.dp, horizontal = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (live) CircularProgressIndicator(Modifier.size(12.dp), color = p.faint, strokeWidth = 1.5.dp)
            Text(
                (if (open) "▾ " else "▸ ") + "${tools.size} thao tác" + if (live) " · ${tools.last().lineSequence().first().take(48)}" else "",
                style = MaterialTheme.typography.bodySmall,
                color = p.faint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        AnimatedVisibility(open) {
            Column(
                Modifier
                    .fillMaxWidth()
                    .padding(top = 4.dp)
                    .background(p.codeBg, RoundedCornerShape(10.dp))
                    .padding(10.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                for (tool in tools) Text(tool, style = Mono, color = p.muted)
            }
        }
    }
}

@Composable
private fun Files(files: List<FileChange>) {
    val p = MapAi.colors
    Column(
        Modifier
            .fillMaxWidth()
            .background(p.side, RoundedCornerShape(10.dp))
            .padding(vertical = 4.dp),
    ) {
        Text(
            "${files.size} tệp đã sửa",
            style = MaterialTheme.typography.labelMedium,
            color = p.faint,
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
        )
        for (file in files) {
            Row(Modifier.padding(horizontal = 12.dp, vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    shortPath(file.path),
                    style = Mono,
                    color = p.ink,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Spacer(Modifier.size(8.dp))
                Text("+${file.added}", style = Mono, color = p.success)
                Spacer(Modifier.size(6.dp))
                Text("−${file.removed}", style = Mono, color = p.accent)
            }
        }
    }
}

@Composable
private fun Queue(
    queued: List<String>,
    sendNowRevision: String?,
    online: Boolean,
    onUnqueue: (Int) -> Unit,
    onSendNow: (Int, String) -> Unit,
) {
    val p = MapAi.colors
    Column(Modifier.fillMaxWidth().background(p.side).padding(horizontal = 12.dp, vertical = 6.dp)) {
        Text("${queued.size} tin nhắn đang chờ", style = MaterialTheme.typography.labelMedium, color = p.faint)
        LazyColumn(Modifier.heightIn(max = 144.dp)) {
            itemsIndexed(queued) { index, prompt ->
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        prompt,
                        style = MaterialTheme.typography.bodyMedium,
                        color = p.muted,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    if (sendNowRevision != null) {
                        TextButton(
                            onClick = { onSendNow(index, sendNowRevision) },
                            enabled = online,
                        ) { Text("Gửi ngay") }
                    }
                    IconButton(onClick = { onUnqueue(index) }, modifier = Modifier.size(32.dp)) {
                        Icon(Icons.Filled.Close, "Bỏ tin này", tint = p.faint, modifier = Modifier.size(16.dp))
                    }
                }
            }
        }
    }
}

@Composable
private fun Composer(
    key: Long,
    enabled: Boolean,
    running: Boolean,
    images: ImageLoader,
    onSend: (String, List<Uri>, (Boolean) -> Unit) -> Unit,
) {
    val p = MapAi.colors
    var text by rememberSaveable(key) { mutableStateOf("") }
    val picked = remember(key) { mutableStateListOf<Uri>() }
    var sending by remember(key) { mutableStateOf(false) }
    val picker = rememberLauncherForActivityResult(
        ActivityResultContracts.PickMultipleVisualMedia(MAX_IMAGES),
    ) { uris -> picked.addAll(uris.filterNot(picked::contains).take(MAX_IMAGES - picked.size)) }

    HorizontalDivider(color = p.border)
    Column(Modifier.fillMaxWidth().background(p.canvas).padding(8.dp)) {
        if (picked.isNotEmpty()) {
            LazyRow(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                contentPadding = PaddingValues(horizontal = 4.dp, vertical = 4.dp),
            ) {
                itemsIndexed(picked, key = { _, uri -> uri.toString() }) { _, uri ->
                    Box {
                        val bitmap = images.thumbnail(uri)
                        Box(Modifier.size(64.dp).clip(RoundedCornerShape(10.dp)).background(p.card)) {
                            bitmap?.let {
                                Image(it.asImageBitmap(), null, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
                            }
                        }
                        Box(
                            Modifier
                                .align(Alignment.TopEnd)
                                .padding(3.dp)
                                .size(20.dp)
                                .background(Color(0xAA000000), CircleShape)
                                .clickable { picked.remove(uri) },
                            contentAlignment = Alignment.Center,
                        ) { Icon(Icons.Filled.Close, "Bỏ ảnh", tint = Color.White, modifier = Modifier.size(12.dp)) }
                    }
                }
            }
        }
        Row(verticalAlignment = Alignment.Bottom) {
            IconButton(
                onClick = { picker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly)) },
                enabled = enabled && picked.size < MAX_IMAGES,
            ) { Icon(Icons.Filled.Add, "Đính kèm ảnh", tint = p.muted) }
            TextField(
                value = text,
                onValueChange = { text = it },
                placeholder = { Text(if (running) "Nhắn tiếp (sẽ xếp hàng)…" else "Nhắn cho agent…", color = p.faint) },
                maxLines = 6,
                shape = RoundedCornerShape(22.dp),
                colors = TextFieldDefaults.colors(
                    focusedContainerColor = p.bubble,
                    unfocusedContainerColor = p.bubble,
                    disabledContainerColor = p.bubble,
                    focusedIndicatorColor = Color.Transparent,
                    unfocusedIndicatorColor = Color.Transparent,
                    disabledIndicatorColor = Color.Transparent,
                    cursorColor = p.accent,
                ),
                modifier = Modifier.weight(1f),
            )
            Spacer(Modifier.size(6.dp))
            val canSend = enabled && !sending && (text.isNotBlank() || picked.isNotEmpty())
            Box(
                Modifier
                    .padding(bottom = 4.dp)
                    .size(48.dp)
                    .clip(CircleShape)
                    .background(if (canSend) p.action else p.card)
                    .clickable(enabled = canSend) {
                        sending = true
                        onSend(text.trim(), picked.toList()) { sent ->
                            if (sent) {
                                text = ""
                                picked.clear()
                            }
                            sending = false
                        }
                    },
                contentAlignment = Alignment.Center,
            ) {
                if (sending) {
                    CircularProgressIndicator(Modifier.size(18.dp), color = Color.White, strokeWidth = 2.dp)
                } else {
                    Icon(Icons.AutoMirrored.Filled.Send, "Gửi", tint = if (canSend) Color.White else p.faint)
                }
            }
        }
    }
}

/** Keeps the file name and its folder: `…/remote/app.rs`. */
private fun shortPath(path: String): String {
    val parts = path.split('/')
    return if (parts.size <= 2) path else "…/" + parts.takeLast(2).joinToString("/")
}
