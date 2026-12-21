"""The TurboDL client: finds the app, starts it when needed, and talks to its local API."""

import os
import time
from datetime import datetime, timezone
from typing import Any, Callable, Dict, Generator, Iterable, List, Optional, Set, Tuple, Union
from urllib.parse import quote

from . import _discover
from ._http import request, stream_lines
from .errors import JobFailed, RateLimited, SignInRequired, TurboDLError
from .job import Job
from .lists import ProfileListRun
from .posts import PostList

API_VERSION = 1
# What a profile read says when the session expired, and when Instagram asked to slow down (the app's words).
SIGNED_OUT = "Instagram signed TurboDL out. Sign in to Instagram again."
SLOW_DOWN = "Instagram asked TurboDL to slow down. Try again in a few minutes."
# When an events stream closes without `end`, how long the app gets to answer again before it counts as quit.
RECONNECT_WINDOW = 5.0
RECONNECT_POLL = 0.25


def _iso_utc(moment: datetime) -> str:
    """`YYYY-MM-DDTHH:MM:SS[.ffffff]Z` in UTC; a naive datetime is taken as UTC."""
    moment = (moment.replace(tzinfo=timezone.utc) if moment.tzinfo is None else moment).astimezone(timezone.utc)
    fraction = ".%06d" % moment.microsecond if moment.microsecond else ""
    return moment.strftime("%Y-%m-%dT%H:%M:%S") + fraction + "Z"


class TurboDL:
    """A connection to the running TurboDL; starts the app when it isn't running (unless `start=False`)."""

    def __init__(self, user_data: Optional[str] = None, start: bool = True, timeout: float = 30.0) -> None:
        self._folder = _discover.user_data_dir(user_data)
        self._start = start
        self._timeout = timeout
        self._cancelled = set()  # type: Set[str]  # ids this client cancelled
        self._port, self._token = _discover.connect(self._folder, start, timeout)
        api = self.info().get("api")
        if api != API_VERSION:
            raise TurboDLError("This turbodl-client speaks API %d, but TurboDL speaks API %s. Update turbodl-client."
                               % (API_VERSION, api))

    def _call(self, method: str, path: str, body: Optional[Dict[str, Any]] = None, timeout: Optional[float] = 60.0) -> Any:
        return request(self._port, self._token, method, path, body, timeout)

    def info(self) -> Dict[str, Any]:
        """The app's name, version, API version and Instagram sign-in state."""
        return self._call("GET", "/v1/info")

    def add(self, url: str, dir: Optional[str] = None, name: Optional[str] = None, *, audio: bool = False,
            max_height: Optional[int] = None, highlights: bool = False, highlights_only: bool = False,
            collections: Optional[List[str]] = None, all_collections: bool = False,
            posts: bool = True, tagged: bool = False, photos: bool = True, videos: bool = True) -> Job:
        """Queues a link and returns its job at once.

        `posts`, `tagged`, `photos` and `videos` choose what an Instagram profile backup saves (the profile's own
        posts, the posts it is tagged in, photos, videos); they need TurboDL 0.9.0 or newer."""
        options = {}  # type: Dict[str, Any]
        if not posts or tagged or not photos or not videos:
            if "profileOptions" not in (self.info().get("features") or []):
                raise TurboDLError("Update TurboDL to 0.9.0 or newer to choose what a profile backup saves.")
            if not posts:
                options["posts"] = False
            if tagged:
                options["tagged"] = True
            if not photos:
                options["photos"] = False
            if not videos:
                options["videos"] = False
        if audio:
            options["audio"] = True
        if max_height is not None:
            options["maxHeight"] = max_height
        if highlights:
            options["highlights"] = True
        if highlights_only:
            options["highlightsOnly"] = True
        if collections:
            options["collections"] = list(collections)
        if all_collections:
            options["allCollections"] = True
        body = {"url": url}  # type: Dict[str, Any]
        if dir is not None:
            body["dir"] = os.path.abspath(dir)
        if name is not None:
            body["name"] = name
        if options:
            body["options"] = options
        return Job(self._call("POST", "/v1/jobs", body)["job"], self)

    def job(self, id: str) -> Job:
        return Job(self._fetch(id), self)

    def jobs(self) -> List[Job]:
        return [Job(j, self) for j in self._call("GET", "/v1/jobs")["jobs"]]

    def cancel(self, id: str) -> Job:
        return Job(self._cancel_raw(id), self)

    def _fetch(self, id: str) -> Dict[str, Any]:
        return self._job_call("GET", "/v1/jobs/" + id, id)

    def _cancel_raw(self, id: str) -> Dict[str, Any]:
        self._cancelled.add(id)
        return self._job_call("POST", "/v1/jobs/" + id + "/cancel", id)

    def _job_call(self, method: str, path: str, id: str) -> Dict[str, Any]:
        return request(self._port, self._token, method, path, not_found="No job %s." % id)["job"]

    def _stream(self, id: str, deadline: Optional[float]) -> Generator[Dict[str, Any], None, None]:
        return stream_lines(self._port, self._token, "/v1/jobs/" + id + "/events", deadline, "No job %s." % id)

    def _reconnect(self, deadline: Optional[float] = None) -> bool:
        """Looks api.json up again (the app may have restarted on another port) for up to RECONNECT_WINDOW seconds;
        raises TimeoutError when `deadline` comes first."""
        began = time.monotonic()
        while True:
            if deadline is not None and time.monotonic() >= deadline:
                raise TimeoutError()
            file = _discover.read_api_file(self._folder)
            if file is not None and file.get("port") is not None and _discover._ping(file["port"], file["token"]):
                self._port, self._token = file["port"], file["token"]
                return True
            if time.monotonic() - began >= RECONNECT_WINDOW:
                return False
            time.sleep(RECONNECT_POLL)

    def get(self, url: str, dir: Optional[str] = None, name: Optional[str] = None, *, audio: bool = False,
            max_height: Optional[int] = None, highlights: bool = False, highlights_only: bool = False,
            collections: Optional[List[str]] = None, all_collections: bool = False,
            posts: bool = True, tagged: bool = False, photos: bool = True, videos: bool = True,
            on_event: Optional[Callable[[Dict[str, Any]], None]] = None) -> Job:
        """Queues a link and waits for it: the finished Job, or the exception for how it ended."""
        job = self.add(url, dir, name, audio=audio, max_height=max_height, highlights=highlights,
                       highlights_only=highlights_only, collections=collections, all_collections=all_collections,
                       posts=posts, tagged=tagged, photos=photos, videos=videos)
        return job.wait(on_event=on_event)

    def posts(self, url: str, since: Union[datetime, str, None] = None, limit: Optional[int] = None,
              known: Optional[Iterable[str]] = None) -> PostList:
        """The posts of an Instagram profile or post, as TurboDL finds them: a PostList, an iterator of Post.

        The app is checked, the list started and its events stream opened when this is called (an old app, or a
        stream that won't open, raises here); the PostList reads the posts, and its `job` follows the list
        (`job.failed_items` counts the posts whose page showed nothing). `since` is a datetime (naive means UTC) or an
        ISO 8601 string; `known` holds post codes to report as details-free stubs. When the list ends it raises as
        `Job.wait()` does (SignInRequired after the posts it could get, RateLimited, JobFailed, Cancelled); a stream
        that breaks raises AppNotReachable. `close()`, leaving early or Ctrl+C cancels the list."""
        if "posts" not in (self.info().get("features") or []):
            raise TurboDLError("Update TurboDL to 0.8.0 or newer to list posts.")
        options = {"postsOnly": True}  # type: Dict[str, Any]
        if since is not None:
            options["since"] = _iso_utc(since) if isinstance(since, datetime) else since
        if limit is not None:
            options["limit"] = limit
        if known is not None:
            options["known"] = list(known)
        job = Job(self._call("POST", "/v1/jobs", {"url": url, "options": options})["job"], self)
        return PostList(self, job)

    def backup_profiles(self, profiles: Iterable[str], wait: Union[Tuple[int, int], int] = (2, 5), *,
                        posts: bool = True, highlights: bool = False, tagged: bool = False, photos: bool = True,
                        videos: bool = True, name: Optional[str] = None) -> ProfileListRun:
        """Starts TurboDL's list of profiles: backs them up one after another, as the Profiles screen's list does.

        `profiles` is a list of names, `@names` or profile links (`read_profile_list()` reads them from a .txt), at
        most 1000; a single string raises TypeError. `wait` is the random wait between two profiles in whole minutes,
        (least, most) or one number; `name` is what the app shows for the list ("API list" when None). Every save
        option is sent as given, with the same defaults as `add()`. Returns a ProfileListRun to follow or stop it.
        The app refuses a second list while one is unfinished (TurboDLError with its message). Needs TurboDL 0.9.0
        or newer."""
        if isinstance(profiles, str):
            # list("nasa") would be the profiles n, a, s
            raise TypeError("profiles must be a list of usernames or links, not a single string")
        if "lists" not in (self.info().get("features") or []):
            raise TurboDLError("Update TurboDL to 0.9.0 or newer to back up a list of profiles.")
        least, most = (wait, wait) if isinstance(wait, int) else wait
        body = {
            "profiles": list(profiles),
            "options": {"posts": posts, "highlights": highlights, "tagged": tagged, "photos": photos, "videos": videos},
            "wait": {"min": least, "max": most},
        }  # type: Dict[str, Any]
        if name is not None:
            body["name"] = name
        return ProfileListRun(self, self._call("POST", "/v1/lists", body)["list"])

    def profile(self, username: str) -> Dict[str, Any]:
        """One Instagram profile as its own page shows it, saving nothing: whether it is private, and more.

        `username` is a name, an `@name` or a profile link; the app reads the name out of it, and anything else raises
        TurboDLError with the app's message. Returns the profile as the app sends it, with the API's keys: `id`,
        `username`, `fullName`, `isPrivate`, `following`, and `postCount` and `picture` when the page gave them, plus
        `limited: True` when it was seen as signed-out visitors see it. `isPrivate` is the profile's own flag, whether
        or not its posts can be seen. Raises SignInRequired when the session expired, RateLimited when Instagram asked
        TurboDL to slow down (nothing is asked of it for 2 minutes then), and JobFailed with the app's message
        otherwise, a profile that doesn't exist included. It waits for its turn among the app's other Instagram reads,
        without a time limit. Needs TurboDL 0.15.0 or newer."""
        if "profile" not in (self.info().get("features") or []):
            raise TurboDLError("Update TurboDL to 0.15.0 or newer to read a profile.")
        r = self._call("GET", "/v1/instagram/profiles/" + quote(username, safe=""), timeout=None)
        kind = r.get("type") if isinstance(r, dict) else None
        if kind == "profile":
            found = dict(r.get("profile") or {})
            if r.get("limited"):
                found["limited"] = True
            return found
        if kind == "signedOut":
            raise SignInRequired(SIGNED_OUT, "signInRequired")
        if kind == "rateLimited":
            raise RateLimited(SLOW_DOWN, "rateLimited")
        if kind == "failed":
            raise JobFailed(r.get("message") or "TurboDL couldn't read the profile.", "error")
        raise TurboDLError("TurboDL answered %s." % kind)

    def instagram_login(self) -> Dict[str, Any]:
        """Opens TurboDL's Instagram sign-in and waits for it: {"signed_in": bool, "username": Optional[str]}."""
        r = self._call("POST", "/v1/instagram/login", {}, timeout=None)
        return {"signed_in": bool(r.get("signedIn")), "username": r.get("username")}

    def instagram_logout(self) -> None:
        self._call("POST", "/v1/instagram/logout", {})
