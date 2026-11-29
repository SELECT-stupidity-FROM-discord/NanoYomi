package eu.kanade.tachiyomi.network

import kotlinx.coroutines.suspendCancellableCoroutine
import okhttp3.Call
import okhttp3.Callback
import okhttp3.Response
import java.io.IOException
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

suspend fun Call.await(): Response = suspendCancellableCoroutine { cont ->
    enqueue(
        object : Callback {
            override fun onResponse(call: Call, response: Response) = cont.resume(response)
            override fun onFailure(call: Call, e: IOException) = cont.resumeWithException(e)
        },
    )
    cont.invokeOnCancellation { cancel() }
}

suspend fun Call.awaitSuccess(): Response {
    val response = await()
    if (!response.isSuccessful) {
        response.close()
        throw HttpException(response.code)
    }
    return response
}

// The anime side of the house speaks RxJava (extensions-lib 14), so bridge calls into observables.

fun Call.asObservable(): rx.Observable<Response> = rx.Observable.create { sub ->
    if (sub.isUnsubscribed) return@create
    enqueue(
        object : okhttp3.Callback {
            override fun onResponse(call: Call, response: Response) {
                if (sub.isUnsubscribed) {
                    response.close()
                    return
                }
                sub.onNext(response)
                if (!sub.isUnsubscribed) sub.onCompleted()
            }
            override fun onFailure(call: Call, e: java.io.IOException) {
                if (sub.isUnsubscribed) return
                sub.onError(e)
            }
        },
    )
    sub.add(rx.subscriptions.Subscriptions.create { cancel() })
}

fun Call.asObservableSuccess(): rx.Observable<Response> = asObservable().map { res ->
    if (!res.isSuccessful) {
        res.close()
        throw HttpException(res.code)
    }
    res
}
