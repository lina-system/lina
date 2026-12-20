<lina-saved-result>
This tool result was too large to show whole ({{ total }} characters).
{% if saved %}LINA saved all of it to: {{ saved }}
That file is yours to read: page through it with `read` for more than this preview.{% else %}LINA could not save the rest of it.{% endif %}

Preview (first {{ head }} chars):
{{ preview }}{% if more %}
...{% endif %}
</lina-saved-result>
