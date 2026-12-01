from hermes_cli.desktop_console import desktop_console_output


def test_source_launch_keeps_interactive_streams():
    with desktop_console_output(source_mode=True) as streams:
        assert streams == {}
