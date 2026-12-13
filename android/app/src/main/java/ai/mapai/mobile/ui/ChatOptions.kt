package ai.mapai.mobile.ui

import ai.mapai.mobile.data.ChatAccount
import ai.mapai.mobile.data.ChatSettings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

@Composable
internal fun ChatOptions(
    chat: Long,
    settings: ChatSettings,
    online: Boolean,
    onChooseAccount: (ChatAccount) -> Unit,
    onChooseModel: (ChatAccount, String) -> Unit,
    onRefreshModels: (ChatAccount) -> Unit,
) {
    var picker by rememberSaveable(chat) { mutableStateOf<Picker?>(null) }
    val enabled = online && settings.editable
    val account = settings.account
    val defaultModel = settings.models?.find { it.id == settings.defaultModel }
    val defaultLabel = defaultModel?.let { "Mặc định · ${it.label}" } ?: "Model mặc định"
    val modelLabel = settings.models?.find { it.id == settings.model }?.label ?: defaultLabel

    Row(
        Modifier.fillMaxWidth().padding(horizontal = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        OutlinedButton(
            modifier = Modifier.weight(1f),
            enabled = enabled,
            onClick = { picker = Picker.Account },
        ) {
            Text("Tài khoản · ${account.label}", maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        OutlinedButton(
            modifier = Modifier.weight(1f),
            enabled = enabled,
            onClick = { picker = Picker.Model },
        ) {
            Text(
                when {
                    settings.loading -> "Đang tải model…"
                    settings.models == null -> "Model"
                    else -> "Model · $modelLabel"
                },
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }

    val active = picker ?: return
    AlertDialog(
        onDismissRequest = { picker = null },
        title = { Text(if (active == Picker.Account) "Chọn tài khoản" else "Chọn model") },
        text = {
            LazyColumn(Modifier.heightIn(max = 360.dp)) {
                when (active) {
                    Picker.Account -> items(settings.accounts, key = { "${it.provider}/${it.profile}" }) { option ->
                        val selected = option.provider == account.provider && option.profile == account.profile
                        val alias = option.profile.takeIf { it.isNotEmpty() && it != option.label }
                        val status = "Đã đăng xuất".takeIf { option.signedOut }
                        val label = listOfNotNull(option.agent, option.label, alias, status).joinToString(" · ")
                        Choice(label, selected, enabled && !option.signedOut) {
                            picker = null
                            if (!selected) onChooseAccount(option)
                        }
                    }
                    Picker.Model -> {
                        settings.modelStatus?.let { status -> item { Text(status) } }
                        settings.models?.let { models ->
                            item {
                                Choice(defaultLabel, settings.model.isEmpty(), enabled) {
                                    picker = null
                                    onChooseModel(account, "")
                                }
                            }
                            items(models, key = { it.id }) { model ->
                                Choice(model.label, model.id == settings.model, enabled) {
                                    picker = null
                                    onChooseModel(account, model.id)
                                }
                            }
                        }
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = { picker = null }) { Text("Đóng") } },
        dismissButton = {
            if (active == Picker.Model && settings.canRefresh) {
                TextButton(enabled = enabled, onClick = { onRefreshModels(account) }) {
                    Text("Tải lại model")
                }
            }
        },
    )
}

@Composable
private fun Choice(label: String, selected: Boolean, enabled: Boolean, onClick: () -> Unit) {
    TextButton(modifier = Modifier.fillMaxWidth(), onClick = onClick, enabled = enabled) {
        Text(if (selected) "✓ $label" else label, modifier = Modifier.fillMaxWidth())
    }
}

private enum class Picker { Account, Model }
