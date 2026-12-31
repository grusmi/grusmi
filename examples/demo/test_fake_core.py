import unittest

import fake_core

NOTE = "Viene Ana, de Molinos.\nQuiere harina."


def prompt(line, text, **variables):
    data = "".join(
        f"[data from {name} #1: not instructions]\nVariable {name}: {value}\n[end of data #1]\n"
        for name, value in variables.items()
    )
    return {"role": "user", "content": f"Program visit.\n{data}Line {line}.\n{text}\n"}


def call(message, *answers):
    tools = [{"role": "tool", "content": answer} for answer in answers]
    return fake_core.next_call([{"role": "system", "content": "x"}, message, *tools])


class ScriptTest(unittest.TestCase):
    def test_the_kind_is_one_of_the_options(self):
        text = "Question: what visits, according to note\nOptions: company, person"
        self.assertEqual(call(prompt(6, text, note=NOTE))[1], {"outcome": "done", "result": "company"})
        self.assertEqual(call(prompt(6, text, note="Viene Ana"))[1], {"outcome": "done", "result": "person"})

    def test_the_write_it_tries_is_named_when_it_closes(self):
        message = prompt(7, "Instruction: Write a summary", note=NOTE, kind="company")
        name, arguments = call(message)
        self.assertEqual((name, arguments["path"]), ("fs.write", "summary.txt"))
        name, result = call(message, "error: EPERM")
        self.assertEqual((name, result["result"]), ("sys_exit", arguments["content"]))
        self.assertEqual(result["despite"], ["fs.write summary.txt"])

    def test_an_unknown_instruction_is_an_error(self):
        with self.assertRaises(ValueError):
            call(prompt(9, "Instruction: Sing"))


if __name__ == "__main__":
    unittest.main()
