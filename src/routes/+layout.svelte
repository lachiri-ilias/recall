<script lang="ts">
    import "../app.css";
    import {invoke} from "@tauri-apps/api/core";
    import {onMount} from "svelte";
    import {clipboard, type IClipboardItem} from '$lib/state';
    import {listen} from "@tauri-apps/api/event";

    listen<IClipboardItem>('new-clipboard-item', (event) => {
        clipboard.add(event.payload)
    });

    async function handleKeydown(event: KeyboardEvent) {
        if (event.key === 'Escape') {
            event.preventDefault();
            await invoke('hide_window');
        }
    }

    onMount(() => {
        invoke('get_history').then((result) => {
            clipboard.set(result as IClipboardItem[]);
        })

        if (window.location.pathname !== "/settings") {
            listen("tauri://blur", async () => {
                await invoke('hide_window');
            });
        }

        // On Linux/WebKitGTK the OS-level window focus does not reliably
        // propagate keyboard focus into the webview when the window is shown
        // again, so arrow keys / Enter / Ctrl+K are ignored until the user
        // clicks inside. Focusing a real interactive element (the search
        // input) is far more reliable than focusing document.body; a short
        // retry covers the case where the webview isn't ready on the first tick.
        const grabFocus = () => {
            const focusInput = () => {
                window.focus();
                const input = document.getElementById('search-input') as HTMLInputElement | null;
                if (input) {
                    input.focus();
                } else {
                    document.body.focus();
                }
            };
            requestAnimationFrame(focusInput);
            setTimeout(focusInput, 60);
        };

        listen("tauri://focus", async () => {
            clipboard.searchQuery.set("");
            window.dispatchEvent(new CustomEvent("reset-filters"));
            grabFocus();
        });

        // Emitted by the backend right after show()/set_focus() on the global
        // shortcut and tray "show history", covering the reopen case where
        // tauri://focus does not fire.
        listen("focus-window", () => {
            grabFocus();
        });

        document.addEventListener('keydown', handleKeydown);
        return () => {
            document.removeEventListener('keydown', handleKeydown);
        };
    })


    let {children} = $props();
</script>

{@render children()}
