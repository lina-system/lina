<persisted-output>
This tool result was too large ({{ total }} characters).
{% if saved %}Full output saved to: {{ saved }}
Read that file to see specific sections of this output.{% else %}The full output could not be saved.{% endif %}

Preview (first {{ head }} chars):
{{ preview }}{% if more %}
...{% endif %}
</persisted-output>
