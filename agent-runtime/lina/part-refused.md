{% if unknown %}This item did not run: `again` names no run of this session that has a result. Give `again` the id of the part's first run, as its result shows it.{% elif declined %}This item did not run: the worker declined this part, and a part a model declines is not given to another model. Report the part as not done, with what the worker said.

What the worker said:
{{first}}{% elif limited %}This item did not run: a limit of the worker's model stopped this part, and a part a limit stops is not given to another model. Report the part as not done and waiting on that limit, with what the worker said.

What the worker said:
{{first}}{% elif running %}This item did not run: this part is being given again by another item.{% else %}This item did not run: this part was already given again once. Report it as not done, with both results.

The first result:
{{first}}

The second result:
{{second}}{% endif %}
