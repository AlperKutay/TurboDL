from turbodl_client import JobFailed, RateLimited, SignInRequired, TurboDLError
from tests.test_client import ClientCase

NASA = {"id": "528817151", "username": "nasa", "fullName": "NASA", "isPrivate": False, "following": False,
        "postCount": 4321}


class ProfileTests(ClientCase):
    def serve(self, **kw):
        t = super().serve(**kw)
        self.stub.features = ["posts", "profileOptions", "lists", "profile"]
        return t

    def test_returns_the_profile_with_limited_when_it_was_seen_signed_out(self) -> None:
        t = self.serve()
        self.stub.profile = (200, {"type": "profile", "profile": dict(NASA), "limited": True})
        self.assertEqual(t.profile("nasa"), dict(NASA, limited=True))
        self.stub.profile = (200, {"type": "profile", "profile": dict(NASA, isPrivate=True, following=True)})
        got = t.profile("nasa")
        self.assertEqual(got, dict(NASA, isPrivate=True, following=True))
        self.assertNotIn("limited", got)

    def test_sends_a_name_an_at_name_or_a_link_as_given_for_the_app_to_read(self) -> None:
        t = self.serve()
        self.stub.profile = (200, {"type": "profile", "profile": dict(NASA)})
        for typed in ["nasa", "@NASA", "https://www.instagram.com/nasa/?hl=en", "not a name"]:
            t.profile(typed)
        self.assertEqual(self.stub.profile_paths, [
            "/v1/instagram/profiles/nasa",
            "/v1/instagram/profiles/%40NASA",
            "/v1/instagram/profiles/https%3A%2F%2Fwww.instagram.com%2Fnasa%2F%3Fhl%3Den",
            "/v1/instagram/profiles/not%20a%20name",
        ])

    def test_raises_sign_in_required_rate_limited_and_job_failed_in_the_apps_words(self) -> None:
        t = self.serve()
        self.stub.profile = (200, {"type": "signedOut"})
        with self.assertRaises(SignInRequired) as signed_out:
            t.profile("nasa")
        self.assertEqual(str(signed_out.exception), "Instagram signed TurboDL out. Sign in to Instagram again.")
        self.assertEqual(signed_out.exception.reason, "signInRequired")

        self.stub.profile = (200, {"type": "rateLimited"})
        with self.assertRaises(RateLimited) as slowed:
            t.profile("nasa")
        self.assertEqual(str(slowed.exception), "Instagram asked TurboDL to slow down. Try again in a few minutes.")
        self.assertEqual(slowed.exception.reason, "rateLimited")

        nothing = "Instagram showed nothing for @nasa: it may not exist, or the page was too slow."
        self.stub.profile = (200, {"type": "failed", "message": nothing})
        with self.assertRaises(JobFailed) as failed:
            t.profile("nasa")
        self.assertEqual(str(failed.exception), nothing)
        self.assertEqual(failed.exception.reason, "error")
        self.assertNotIsInstance(failed.exception, (SignInRequired, RateLimited))

    def test_raises_the_apps_refusal_of_something_that_isnt_a_profile(self) -> None:
        t = self.serve()
        self.stub.profile = (400, {"error": "\"not a name\" isn't a profile."})
        with self.assertRaises(TurboDLError) as refused:
            t.profile("not a name")
        self.assertNotIsInstance(refused.exception, JobFailed)
        self.assertEqual(str(refused.exception), "\"not a name\" isn't a profile.")

    def test_raises_for_an_answer_it_doesnt_know(self) -> None:
        t = self.serve()
        self.stub.profile = (200, {"type": "somethingNew"})
        with self.assertRaises(TurboDLError) as unknown:
            t.profile("nasa")
        self.assertEqual(str(unknown.exception), "TurboDL answered somethingNew.")

    def test_asks_for_a_newer_app_and_sends_nothing_when_it_cant_read_profiles(self) -> None:
        t = self.serve()
        self.stub.features = ["posts", "profileOptions", "lists"]
        with self.assertRaises(TurboDLError) as old:
            t.profile("nasa")
        self.assertEqual(str(old.exception), "Update TurboDL to 0.15.0 or newer to read a profile.")
        self.assertEqual(self.stub.profile_paths, [])

    def test_is_version_0_5_0(self) -> None:
        import os
        import turbodl_client
        self.assertEqual(turbodl_client.__version__, "0.5.0")
        here = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        with open(os.path.join(here, "pyproject.toml"), encoding="utf-8") as fh:
            self.assertIn('version = "0.5.0"', fh.read())
