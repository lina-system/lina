# `clarify`

`clarify` opens a question card for the person and returns `{"asked"}`: the call does not wait, the turn ends, and the
person's answer comes as a new message. How the card is opened, how it is answered and what a stop does are in
[questions.md](../questions.md). A call asks one question: the several-question form of the Python tool is not
carried. `choices` offers at most 4 answers of at most 8000 characters each, blank ones are dropped, and without
`choices` the question is open-ended. `recommend`, when set, is one of those choices. The app shows that choice first
and filled in. Leave it out when there is no real ground for one. `judgement`, false unless set, marks a decision on
the person's ground: the to-do its card opens is a judgement ([work.md](../work.md)). The question is one sentence, the
question alone: a question of two sentences or two lines asks nobody, so the recommendation goes in `recommend` and no
count, no word on what happens without an answer and no offer to answer the rest as recommended goes in the text. A
call with a blank question, with choices that are all blank, with a broken limit or with a `recommend` that is not one
of the choices asks nobody, and its result is an error.
