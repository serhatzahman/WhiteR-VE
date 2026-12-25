package com.whiterve.android.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Dashboard
import androidx.compose.material.icons.outlined.Dns
import androidx.compose.material.icons.outlined.Hub
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.whiterve.android.R

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun WhiteRApp() {
    var selectedTab by remember { mutableIntStateOf(0) }
    val labels = listOf(
        stringResource(R.string.nav_overview),
        stringResource(R.string.nav_workloads),
        stringResource(R.string.nav_network_dr),
        stringResource(R.string.nav_settings),
    )
    val icons = listOf(
        Icons.Outlined.Dashboard,
        Icons.Outlined.Dns,
        Icons.Outlined.Hub,
        Icons.Outlined.Settings,
    )

    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(text = stringResource(R.string.app_name), fontSize = 18.sp)
                        Text(
                            text = stringResource(R.string.app_subtitle),
                            fontSize = 8.sp,
                            letterSpacing = 0.4.sp,
                        )
                    }
                },
            )
        },
        bottomBar = {
            NavigationBar {
                labels.forEachIndexed { idx, label ->
                    NavigationBarItem(
                        selected = selectedTab == idx,
                        onClick = { selectedTab = idx },
                        icon = { Icon(icons[idx], contentDescription = label) },
                        label = { Text(label) },
                    )
                }
            }
        },
    ) { padding ->
        Column(modifier = Modifier.padding(padding).padding(16.dp)) {
            Text(text = labels[selectedTab])
        }
    }
}
