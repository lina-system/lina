# `clarify`

`clarify` puts a question to the person through the app and returns `{"question", "answer"}`; how the question
reaches the app, how it is answered and what a stop does are in [questions.md](../questions.md). A call asks one
question: the several-question form of the Python tool is not carried. `choices` offers at most 4 answers of at most
8000 characters each, blank ones are dropped, and without `choices` the question is open-ended. A call with a blank
question, with choices that are all blank or with a broken limit asks nobody, and its result is an error.
