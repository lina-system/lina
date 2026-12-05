# What the app keeps in the browser

The app keeps its app token and this device's settings (`lina-app:token` and the like) until the person forgets the device, and a copy of the core's last answers (`lina-app:stored:<origin>`) that only the build that wrote it reads, so it is dropped when another build opens, when the core refuses the token, and when the app fails to draw from it.

Per agent, the app keeps the time of the last message that chat had when this device last showed it, as the screen or in the to-do list panel (`lina-app:seen`, as the core states it), so the chat list can dot a chat that has a newer message. The time moves only once that chat has drawn its messages: a chat whose history failed to load, or that was left before it loaded, keeps its dot. It is read and written only by this device.
