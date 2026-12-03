import os

app = defines["app"]
files = [app]
symlinks = {"Applications": "/Applications"}
icon_locations = {os.path.basename(app): (156, 176), "Applications": (444, 176)}
background = defines["background"]
icon = defines["icon"]
window_rect = ((180, 130), (600, 330))
icon_size = 104
text_size = 14
show_status_bar = False
show_tab_view = False
show_toolbar = False
show_pathbar = False
show_sidebar = False
format = "UDZO"
