package ai.mapai.mobile.ui

import ai.mapai.mobile.data.ChatSummary
import ai.mapai.mobile.data.Phase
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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ChatListScreen(
    chats: List<ChatSummary>,
    phase: Phase,
    computer: String?,
    notice: String?,
    snackbar: SnackbarHostState,
    onOpen: (Long) -> Unit,
    onNewChat: () -> Unit,
    onRepair: () -> Unit,
) {
    val p = MapAi.colors
    var menu by remember { mutableStateOf(false) }
    Scaffold(
        containerColor = p.canvas,
        snackbarHost = { SnackbarHost(snackbar) },
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text("Map AI", style = MaterialTheme.typography.titleLarge)
                        ConnectionLine(phase, computer)
                    }
                },
                actions = {
                    IconButton(onClick = { menu = true }) { Icon(Icons.Filled.MoreVert, "Tùy chọn") }
                    DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                        DropdownMenuItem(text = { Text("Ghép nối lại") }, onClick = { menu = false; onRepair() })
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = p.canvas),
            )
        },
        floatingActionButton = {
            if (phase == Phase.Online) {
                ExtendedFloatingActionButton(
                    onClick = onNewChat,
                    containerColor = p.action,
                    contentColor = Color.White,
                    icon = { Icon(Icons.Filled.Add, null) },
                    text = { Text("Chat mới") },
                )
            }
        },
    ) { padding ->
        LazyColumn(
            Modifier.fillMaxSize().padding(padding),
            contentPadding = PaddingValues(start = 12.dp, end = 12.dp, top = 4.dp, bottom = 96.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            notice?.let { text ->
                item(key = "notice") {
                    Text(
                        text,
                        style = MaterialTheme.typography.bodyMedium,
                        color = p.accent,
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(bottom = 8.dp)
                            .background(p.bubble, RoundedCornerShape(10.dp))
                            .padding(12.dp),
                    )
                }
            }
            if (chats.isEmpty() && phase == Phase.Online) {
                item(key = "empty") {
                    Box(Modifier.fillMaxWidth().padding(top = 80.dp), contentAlignment = Alignment.Center) {
                        Text("Chưa có cuộc trò chuyện nào.", color = p.faint)
                    }
                }
            }
            items(chats, key = { it.id }) { chat -> ChatRow(chat) { onOpen(chat.id) } }
        }
    }
}

@Composable
private fun ChatRow(chat: ChatSummary, onClick: () -> Unit) {
    val p = MapAi.colors
    Row(
        Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f)) {
            Text(
                chat.title,
                style = MaterialTheme.typography.bodyLarge,
                color = p.ink,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Spacer(Modifier.height(4.dp))
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                Tag(chat.agent)
                chat.folder?.let {
                    Text(it, style = MaterialTheme.typography.bodySmall, color = p.faint, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
        Spacer(Modifier.size(10.dp))
        when {
            chat.running -> CircularProgressIndicator(Modifier.size(18.dp), color = p.accent, strokeWidth = 2.dp)
            chat.blocked -> Tag("Bị chặn", color = p.accent)
            chat.queued > 0 -> Tag("${chat.queued} đang chờ")
        }
    }
}
