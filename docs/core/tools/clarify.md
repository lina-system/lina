# `clarify`

`clarify` puts a question to the person through the app and returns `{"question", "answer"}`; how the question
reaches the app, how it is answered and what a stop does are in [questions.md](../questions.md). A call asks one
question: the several-question form of the Python tool is not carried. `choices` offers at most 4 answers of at most
8000 characters each, blank ones are dropped, and without `choices` the question is open-ended. `recommend`, when
set, is one of those choices. The app shows that choice first and filled in. Leave it out when there is no real
ground for one. `judgement`, false unless set, marks a decision on the person's ground: the to-do an unanswered
question becomes is a judgement ([work.md](../work.md)). The question is one sentence, the question alone: a question of two sentences or two lines asks nobody, so the recommendation goes in `recommend` and no count, no word on what happens without an answer and no offer to answer the rest as recommended goes in the text. A call with a blank question, with choices that are all
blank, with a broken limit or with a `recommend` that is not one of the choices asks nobody, and its result is an
error.
